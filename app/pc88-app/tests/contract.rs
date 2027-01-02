//! Names, numbers and messages that the CLI, MCP and UI share.

use std::error::Error;
use std::io;
use std::path::PathBuf;

use pc88_app::storage::{Protection, StorageError};
use pc88_app::{
    BasicMode, BootConfig, BootInputError, BootPatch, BootSource, Command, Cpu, CpuClock, Drive,
    ExecutionEffect, ExecutionUnit, ExtRamSize, Key, KeyAction, LaunchError, MemoryLocation,
    MemoryRegion, Reset, ResolvedSource, Session, SessionError, SessionMode, SoundChip, StateError,
    StoppedAt, Volume, WATCH_CAPACITY, WatchError, WatchHit, encode_png,
};
use pc88_machine::RunError;

fn units(count: u32) -> std::num::NonZeroU32 {
    std::num::NonZeroU32::new(count).unwrap()
}

#[test]
fn extended_ram_sizes_round_trip_through_their_names() {
    for (size, name, cards) in [
        (ExtRamSize::None, "none", 0),
        (ExtRamSize::Kb128, "128kb", 1),
        (ExtRamSize::Mb1, "1mb", 8),
    ] {
        assert_eq!(size.name(), name);
        assert_eq!(size.cards(), cards);
        assert_eq!(ExtRamSize::parse(name), Some(size));
        assert_eq!(
            BootPatch::default().with_ext_ram(Some(name)),
            Ok(BootPatch {
                ext_ram: Some(size),
                ..BootPatch::default()
            })
        );
    }
    assert_eq!(ExtRamSize::parse("2mb"), None);
    assert_eq!(
        BootPatch::default().with_ext_ram(Some("2mb")),
        Err(BootInputError::ExtRam("2mb".into()))
    );
}

#[test]
fn boot_patches_accept_only_the_named_modes_and_clocks() {
    for (name, mode) in [
        ("n-basic", BasicMode::N),
        ("n88-v1s", BasicMode::V1Soft),
        ("n88-v1h", BasicMode::V1Hard),
        ("n88-v2", BasicMode::V2),
    ] {
        let patch = BootPatch::parse(Some(name), Some("4mhz")).unwrap();
        assert_eq!(patch.basic_mode, Some(mode));
        assert_eq!(patch.cpu_clock, Some(CpuClock::Mhz4));
    }
    for (error, message) in [
        (
            BootPatch::parse(Some("n88"), None).unwrap_err(),
            "invalid BASIC mode \"n88\"",
        ),
        (
            BootPatch::parse(None, Some("5mhz")).unwrap_err(),
            "invalid CPU clock \"5mhz\"",
        ),
        (
            BootInputError::ExtRam("2mb".into()),
            "invalid extended RAM size \"2mb\"",
        ),
    ] {
        assert_eq!(error.to_string(), message);
    }
}

#[test]
fn a_resolved_boot_converts_back_to_a_configuration_with_the_same_settings() {
    for (source, mounted, resolved) in [
        (BootSource::Rom, true, ResolvedSource::Rom),
        (BootSource::Disk, false, ResolvedSource::Disk),
    ] {
        let config = BootConfig {
            basic_mode: BasicMode::V1Hard,
            cpu_clock: CpuClock::Mhz4,
            boot_source: source,
            sound_chip: SoundChip::Ym2203,
            ext_ram: ExtRamSize::Mb1,
        };
        let active = config.resolve(mounted);
        assert_eq!(active.boot_source, resolved);
        assert_eq!(BootConfig::from(active), config);
    }
}

#[test]
fn drives_convert_between_public_numbers_and_zero_based_units() {
    assert_eq!(Drive::from_number(0), None);
    assert_eq!(Drive::from_number(1), Some(Drive::One));
    assert_eq!(Drive::from_number(2), Some(Drive::Two));
    assert_eq!(Drive::from_number(3), None);
    for drive in Drive::ALL {
        assert_eq!(drive.unit() + 1, drive.number());
        assert_eq!(Drive::from_number(drive.number()), Some(drive));
    }
}

#[test]
fn commands_report_whether_they_observe_change_or_run_the_guest() {
    use ExecutionEffect::{ChangeState, Observe, RunGuest};
    let key = Key::new(2, 1).unwrap();
    let path = PathBuf::from("a.d88");
    let commands = [
        (Command::Status, Observe),
        (Command::ReadText, Observe),
        (Command::Screenshot { path: None }, Observe),
        (Command::DiskImages { path: path.clone() }, Observe),
        (Command::Pause, ChangeState),
        (Command::Resume, ChangeState),
        (Command::SetBoot(BootConfig::default()), ChangeState),
        (Command::Reset(Reset::Warm), ChangeState),
        (Command::Key(KeyAction::Down(key)), ChangeState),
        (Command::Key(KeyAction::Up(key)), ChangeState),
        (Command::Key(KeyAction::ReleaseAll), ChangeState),
        (
            Command::Key(KeyAction::Tap {
                key,
                frames: units(1),
            }),
            RunGuest,
        ),
        (
            Command::Step {
                cpu: Cpu::Main,
                count: units(1),
            },
            RunGuest,
        ),
        (
            Command::RunFrames {
                frames: units(1),
                screenshot: false,
            },
            RunGuest,
        ),
        (
            Command::TypeText {
                text: "A".into(),
                max_frames: units(1),
            },
            RunGuest,
        ),
        (
            Command::Mount {
                drive: Drive::One,
                path,
                image_index: 0,
                write_protected: false,
            },
            ChangeState,
        ),
        (Command::Eject { drive: Drive::One }, ChangeState),
        (
            Command::SetWriteProtect {
                drive: Drive::One,
                protected: true,
            },
            ChangeState,
        ),
        (Command::SetVolume(Volume::FULL), ChangeState),
    ];
    for (command, effect) in commands {
        assert_eq!(command.execution_effect(), effect, "{command:?}");
    }
}

#[test]
fn the_default_volume_is_eighty_percent() {
    assert_eq!(Volume::default().percent(), 80);
}

#[test]
fn any_one_protection_makes_a_disk_read_only() {
    assert!(!Protection::default().effective());
    for protection in [
        Protection {
            host: true,
            ..Protection::default()
        },
        Protection {
            header: true,
            ..Protection::default()
        },
        Protection {
            user: true,
            ..Protection::default()
        },
    ] {
        assert!(protection.effective(), "{protection:?}");
    }
}

fn conflict() -> StorageError {
    StorageError::Conflict {
        path: "a.d88".into(),
        reason: "changed".into(),
    }
}

fn unreadable() -> StorageError {
    StorageError::Io {
        path: "a.d88".into(),
        source: io::Error::other("gone"),
    }
}

#[test]
fn storage_errors_name_the_file_and_keep_the_system_error() {
    let missing = StorageError::MissingRom {
        name: "N88.ROM",
        directories: vec!["roms".into()],
    };
    for (error, message) in [
        (unreadable(), "a.d88: gone"),
        (conflict(), "a.d88: changed"),
        (missing, "missing required ROM N88.ROM in [\"roms\"]"),
        (
            StorageError::WriteUnavailable {
                path: "a.d88".into(),
            },
            "a.d88: D88 write-back unavailable",
        ),
    ] {
        assert_eq!(error.to_string(), message);
    }
    assert_eq!(unreadable().source().unwrap().to_string(), "gone");
    assert!(conflict().source().is_none());
}

#[test]
fn launch_errors_describe_and_expose_their_cause() {
    let canceled = |save| LaunchError::MediaCanceled { save };
    for (error, message, source) in [
        (
            LaunchError::from(conflict()),
            "a.d88: changed",
            Some("a.d88: changed"),
        ),
        (
            LaunchError::from(SessionError::Closing),
            "session is closing",
            Some("session is closing"),
        ),
        (canceled(None), "Media change canceled: shutdown", None),
        (
            canceled(Some(Ok(()))),
            "Media change canceled: shutdown (old media saved)",
            None,
        ),
        (
            canceled(Some(Err(Box::new(conflict().into())))),
            "Media change canceled: shutdown (save failed: a.d88: changed)",
            Some("a.d88: changed"),
        ),
        (
            LaunchError::ImageIndex {
                path: "a.d88".into(),
                index: 2,
                count: 1,
            },
            "a.d88: image index 2 is outside 0..1",
            None,
        ),
        (LaunchError::InvalidCalendar, "invalid guest RTC seed", None),
    ] {
        assert_eq!(error.to_string(), message);
        assert_eq!(
            error.source().map(ToString::to_string).as_deref(),
            source,
            "{message}"
        );
    }
}

#[test]
fn session_errors_name_the_drive_the_progress_and_the_watch() {
    let at = StoppedAt {
        id: 7,
        hit: WatchHit {
            watch: 0,
            pc: 0,
            address: 0,
            location: MemoryLocation::Region(MemoryRegion::Ram, 0),
            value: 0,
            before: 0,
            after: 0,
            via_alu: false,
            tick: 0,
            frame: 0,
        },
    };
    for (error, message) in [
        (SessionError::Closing, "session is closing"),
        (
            SessionError::Headless,
            "headless sessions do not run in real time",
        ),
        (SessionError::DriveReserved(Drive::Two), "drive 2 is busy"),
        (SessionError::EmptyDrive(Drive::One), "drive 1 is empty"),
        (
            SessionError::UnsavedMedia(Drive::One),
            "drive 1 has unsaved changes",
        ),
        (
            SessionError::MountRejected(Drive::Two),
            "drive 2 rejected the mount",
        ),
        (
            SessionError::Guest(RunError::MissingSubCpu),
            "the disk compatibility route has no sub CPU",
        ),
        (
            SessionError::Interrupted {
                unit: ExecutionUnit::Instructions,
                completed: 3,
            },
            "shutdown interrupted after 3 instructions",
        ),
        (
            SessionError::Interrupted {
                unit: ExecutionUnit::Frames,
                completed: 1,
            },
            "shutdown interrupted after 1 frames",
        ),
        (
            SessionError::Watch {
                unit: ExecutionUnit::Frames,
                completed: 0,
                at,
            },
            "stopped by watch 7",
        ),
        (
            SessionError::GenerationOverflow,
            "session generation overflow",
        ),
    ] {
        assert_eq!(error.to_string(), message);
    }
}

#[test]
fn watch_and_state_errors_explain_the_limit() {
    for (error, message) in [
        (
            WatchError::Full,
            format!("{WATCH_CAPACITY} watches are set already; remove one first"),
        ),
        (
            WatchError::OutOfRange(0x10000),
            "the range runs past FFFF".into(),
        ),
        (WatchError::OutOfRange(0x1000), "offsets run 0-FFF".into()),
        (WatchError::Empty, "length must be at least 1".into()),
    ] {
        assert_eq!(error.to_string(), message);
    }
    for (error, message) in [
        (StateError::Busy, "disk operation in progress"),
        (StateError::Version(2), "unsupported save state version 2"),
        (StateError::Corrupt, "invalid or damaged save state"),
        (StateError::TooLarge, "save state exceeds the size limit"),
        (
            StateError::RomMismatch,
            "save state requires different ROMs",
        ),
        (StateError::Media(conflict()), "a.d88: changed"),
        (StateError::Encode("no room".into()), "no room"),
        (StateError::Io(io::Error::other("gone")), "gone"),
    ] {
        assert_eq!(error.to_string(), message);
    }
}

#[test]
fn encoded_png_holds_the_guest_pixels() {
    let session = Session::new(
        BootConfig::default(),
        SessionMode::Headless,
        Default::default(),
        Default::default(),
    );
    let mut frame = session.observe_screen().value;
    frame.pixels[1] = 0x12_3456;
    let png = encode_png(&frame).unwrap();
    let mut reader = png::Decoder::new(io::Cursor::new(png)).read_info().unwrap();
    let mut pixels = vec![0; reader.output_buffer_size().unwrap()];
    let info = reader.next_frame(&mut pixels).unwrap();
    assert_eq!((info.width, info.height), (640, 400));
    assert_eq!(info.color_type, png::ColorType::Rgb);
    assert_eq!(pixels, frame.to_rgb8());
}
