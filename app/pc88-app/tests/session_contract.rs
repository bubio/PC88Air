use std::cell::Cell;
use std::num::NonZeroU32;

use pc88_app::{
    BasicMode, BootConfig, BootInputError, BootPatch, BootSource, Cpu, CpuClock, Drive,
    ExecutionUnit, Key, KeyAction, ResolvedSource, Session, SessionError, SessionMode,
};
use pc88_machine::RomSet;

#[test]
fn boot_resolution_and_staging_preserve_the_committed_snapshot() {
    let config = BootConfig::default();
    assert_eq!(config.resolve(false).boot_source, ResolvedSource::Rom);
    assert_eq!(config.resolve(true).boot_source, ResolvedSource::Disk);
    let mut session = Session::new(
        config,
        SessionMode::Headless,
        Default::default(),
        Default::default(),
    );
    let initial = session.snapshot();
    let pending = BootConfig {
        basic_mode: BasicMode::V1Soft,
        boot_source: BootSource::Auto,
        ..config
    };
    assert_eq!(session.stage_boot(pending).unwrap().generation, 1);
    assert_eq!(session.stage_boot(pending).unwrap().generation, 1);
    assert_eq!(
        session.next_boot_config(BootPatch::parse(None, Some("8mhz")).unwrap()),
        BootConfig {
            cpu_clock: CpuClock::Mhz8,
            ..pending
        }
    );
    assert_eq!(
        BootPatch::parse(None, Some("16mhz")),
        Err(BootInputError::CpuClock("16mhz".to_owned()))
    );
    let staged = session.snapshot();
    assert_eq!(staged.pending_boot, Some(pending));
    assert_eq!(staged.active_boot, initial.active_boot);
    assert_eq!(staged.guest_tick, initial.guest_tick);
    assert_eq!(session.set_running(true), Err(SessionError::Headless));
    session.reserve_drive(Drive::One).unwrap();
    assert_eq!(
        session.reserve_drive(Drive::One),
        Err(SessionError::DriveReserved(Drive::One))
    );
    session.reserve_drive(Drive::Two).unwrap();
    session.release_drive(Drive::One);
    session.reserve_drive(Drive::One).unwrap();
    assert_eq!(session.snapshot(), staged);
}

#[test]
fn next_cold_boot_keeps_auto_after_it_resolved() {
    let session = Session::new(
        BootConfig::default(),
        SessionMode::Headless,
        Default::default(),
        Default::default(),
    );
    assert_eq!(
        session.snapshot().active_boot.boot_source,
        ResolvedSource::Rom
    );
    assert_eq!(
        session.snapshot().active_config.boot_source,
        BootSource::Auto
    );
    assert_eq!(
        session.next_boot_config(BootPatch::default()).boot_source,
        BootSource::Auto
    );
}

fn units(count: u32) -> NonZeroU32 {
    NonZeroU32::new(count).unwrap()
}

#[test]
fn managed_input_stops_on_frame_boundaries_and_releases_only_its_keys() {
    let mut session = Session::new(
        BootConfig::default(),
        SessionMode::Paused,
        RomSet {
            n88: vec![0xf3, 0x76],
            ..RomSet::default()
        },
        Default::default(),
    );
    let held = Key::new(8, 6).unwrap();
    let a = Key::new(2, 1).unwrap();
    session.set_guest_key(held, true).unwrap();
    let checks = Cell::new(0);
    let stop = || {
        let count = checks.get();
        checks.set(count + 1);
        count >= 2
    };
    let tap = session.execute_key_until(
        KeyAction::Tap {
            key: a,
            frames: units(3),
        },
        Some(&stop),
    );
    assert_eq!(
        tap,
        Err(SessionError::Interrupted {
            unit: ExecutionUnit::Frames,
            completed: 1
        })
    );
    assert_eq!(session.snapshot().frame_count, 1);
    assert!(!session.machine().key_pressed(a));
    assert!(session.machine().key_pressed(held));

    checks.set(0);
    let stop = || {
        let count = checks.get();
        checks.set(count + 1);
        count >= 3
    };
    let text = session.execute_text_until("AB", units(24), Some(&stop));
    assert_eq!(
        text,
        Err(SessionError::Interrupted {
            unit: ExecutionUnit::Frames,
            completed: 2
        })
    );
    assert_eq!(session.snapshot().frame_count, 3);
    assert!(!session.machine().key_pressed(a));
    assert!(session.machine().key_pressed(held));
    assert!(session.automatic_frame().unwrap().is_none());

    checks.set(0);
    let after_last_frame = || {
        let count = checks.get();
        checks.set(count + 1);
        count >= 13
    };
    let completed = session
        .execute_text_until("A", units(12), Some(&after_last_frame))
        .unwrap();
    assert_eq!(completed.value.frames, 12);
    assert!(completed.value.complete);
    assert!(after_last_frame());
    assert_eq!(session.snapshot().frame_count, 15);
}

#[test]
fn managed_step_stops_before_the_next_instruction() {
    let mut session = Session::new(
        BootConfig::default(),
        SessionMode::Paused,
        RomSet {
            n88: vec![0, 0, 0, 0x76],
            ..RomSet::default()
        },
        Default::default(),
    );
    let checks = Cell::new(0);
    let stop = || {
        let count = checks.get();
        checks.set(count + 1);
        count >= 2
    };
    assert_eq!(
        session.execute_steps_until(Cpu::Main, units(3), Some(&stop)),
        Err(SessionError::Interrupted {
            unit: ExecutionUnit::Instructions,
            completed: 2
        }),
    );
    assert_eq!(session.machine().main_cpu().registers.pc, 2);
    assert_eq!(session.snapshot().frame_count, 0);
}

#[test]
fn stepping_and_observing_share_the_committed_generation() {
    let mut session = Session::new(
        BootConfig::default(),
        SessionMode::Headless,
        RomSet {
            n88: vec![0xf3, 0xfd, 0xcb, 0xfe, 0x06],
            disk_rom: vec![0x00, 0x00, 0x76],
            ..RomSet::default()
        },
        Default::default(),
    );
    let step = session.execute_steps(Cpu::Main, units(1)).unwrap();
    assert_eq!(step.value.executed, 1);
    assert_eq!(step.value.registers.pc, 1);
    assert_eq!(step.value.next.bytes, [0xfd, 0xcb, 0xfe, 0x06]);
    assert_eq!(step.value.next.mnemonic, "RLC (IY-02H)");
    let before = session.observe_status();
    assert_eq!(before.generation, step.generation);
    assert_eq!(before.value.snapshot.frame_count, 0);
    let screen = session.observe_screen();
    assert_eq!((screen.value.width, screen.value.height), (640, 400));
    assert_eq!(screen.value.pixels.len(), 640 * 400);
    assert_eq!(screen.generation, before.generation);
    assert_eq!(session.observe_text().generation, before.generation);
    assert_eq!(session.observe_status(), before);
    let disk = session.execute_steps(Cpu::Sub, units(1)).unwrap();
    assert_eq!(disk.value.registers.pc, 2);
    assert_eq!(disk.value.next.mnemonic, "HALT");
}

#[test]
fn text_limits_release_owned_keys_and_leave_preexisting_keys_pressed() {
    let mut session = Session::new(
        BootConfig::default(),
        SessionMode::Headless,
        RomSet {
            n88: vec![0xf3, 0x76],
            ..RomSet::default()
        },
        Default::default(),
    );
    let shift = Key::new(8, 6).unwrap();
    let a = Key::new(2, 1).unwrap();
    assert_eq!(
        session.execute_key(KeyAction::Down(shift)).unwrap().value,
        0
    );
    assert_eq!(session.snapshot().frame_count, 0);
    let limited = session.execute_text("AB", units(2)).unwrap();
    assert_eq!(limited.value.frames, 2);
    assert!(!limited.value.complete);
    assert!(session.machine().key_pressed(shift));
    assert!(!session.machine().key_pressed(a));
    let encoded = session.execute_text("漢A  ", units(12)).unwrap();
    assert_eq!(encoded.value.frames, 12);
    assert!(!encoded.value.complete);
    let exact = session.execute_text("漢ｱ", units(12)).unwrap();
    assert_eq!(exact.value.frames, 12);
    assert!(exact.value.complete);
    let before_invalid = session.snapshot();
    assert_eq!(
        session.execute_text("A🧪", units(12)).unwrap().value.frames,
        0
    );
    assert_eq!(session.snapshot(), before_invalid);
    let tap = session
        .execute_key(KeyAction::Tap {
            key: shift,
            frames: units(3),
        })
        .unwrap();
    assert_eq!(tap.value, 6);
    assert!(session.machine().key_pressed(shift));
    session.execute_key(KeyAction::ReleaseAll).unwrap();
    assert!(!session.machine().key_pressed(shift));
    assert_eq!(session.execute_frames(units(1)).unwrap().value, 1);
    assert_eq!(session.snapshot().frame_count, 33);
}
