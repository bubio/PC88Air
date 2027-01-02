//! Watches, named checkpoints, audio capture and memory reads of a session.

use std::num::NonZeroU32;

use pc88_app::{
    BootConfig, CHECKPOINT_CAPACITY, Cpu, ExecutionUnit, Key, KeyAction, MemoryRegion, Session,
    SessionError, SessionMode, StateError, Volume, WATCH_CAPACITY, WatchEntry, WatchError,
    WatchSpace, WriteWatch,
};
use pc88_machine::{RomSet, RunError};
use pc88_storage::FsStorage;

/// Writes 41H to 9000H, then increments 9001H once the A key is down.
const PROGRAM: [u8; 18] = [
    0xf3, // 0000 DI
    0x3e, 0x41, // 0001 LD A,41H
    0x32, 0x00, 0x90, // 0003 LD (9000H),A
    0x21, 0x01, 0x90, // 0006 LD HL,9001H
    0xdb, 0x02, // 0009 IN A,(2)
    0xe6, 0x02, // 000B AND 2
    0x20, 0xfa, // 000D JR NZ,0009H
    0x34, // 000F INC (HL)
    0x18, 0xf7, // 0010 JR 0009H
];

fn session_in(mode: SessionMode, disk_rom: Vec<u8>) -> Session {
    let roms = RomSet {
        n88: PROGRAM.to_vec(),
        disk_rom,
        ..RomSet::default()
    };
    Session::new(BootConfig::default(), mode, roms, Default::default())
}

fn session() -> Session {
    session_in(SessionMode::Headless, Vec::new())
}

fn units(count: u32) -> NonZeroU32 {
    NonZeroU32::new(count).unwrap()
}

fn cpu_watch(start: usize, length: usize) -> WriteWatch {
    WriteWatch {
        space: WatchSpace::Cpu,
        start,
        length,
    }
}

fn region_watch(region: MemoryRegion, start: usize, length: usize) -> WriteWatch {
    WriteWatch {
        space: WatchSpace::Region(region),
        start,
        length,
    }
}

/// The unit, count and watch id of a run that a watch stopped.
fn stop<T: std::fmt::Debug>(result: Result<T, SessionError>) -> (ExecutionUnit, u32, u32) {
    match result {
        Err(SessionError::Watch {
            unit,
            completed,
            at,
        }) => (unit, completed, at.id),
        other => panic!("no watch stopped the run: {other:?}"),
    }
}

#[test]
fn watches_must_fit_their_space_and_the_capacity() {
    let mut session = session();
    for (watch, error) in [
        (cpu_watch(0, 0), WatchError::Empty),
        (cpu_watch(0xffff, 2), WatchError::OutOfRange(0x10000)),
        (
            region_watch(MemoryRegion::TextRam, 0xff0, 0x11),
            WatchError::OutOfRange(0x1000),
        ),
    ] {
        assert_eq!(session.add_watch(watch), Err(error));
    }
    assert!(session.watches().is_empty());
    let whole = session.add_watch(cpu_watch(0, 0x10000)).unwrap();
    let last = session
        .add_watch(region_watch(MemoryRegion::TextRam, 0xff0, 0x10))
        .unwrap();
    assert_eq!((whole.id, last.id), (1, 2));
    assert_eq!(session.watches(), [whole, last]);
    for address in 2..WATCH_CAPACITY {
        session.add_watch(cpu_watch(address, 1)).unwrap();
    }
    assert_eq!(session.add_watch(cpu_watch(0, 1)), Err(WatchError::Full));
    assert_eq!(session.watches().len(), WATCH_CAPACITY);
}

#[test]
fn removing_a_watch_disarms_only_that_one_and_never_reuses_its_id() {
    let mut session = session();
    let first = session.add_watch(cpu_watch(0x9000, 1)).unwrap();
    let second = session.add_watch(cpu_watch(0x9001, 1)).unwrap();
    assert!(!session.remove_watch(3));
    assert!(session.remove_watch(first.id));
    assert!(!session.remove_watch(first.id));
    assert_eq!(session.watches(), [second]);
    // The write to 9000H passes, and the remaining watch keeps its own id.
    session.execute_frames(units(1)).unwrap();
    session
        .execute_key(KeyAction::Down(Key::new(2, 1).unwrap()))
        .unwrap();
    assert_eq!(
        stop(session.execute_frames(units(2))),
        (ExecutionUnit::Frames, 0, second.id)
    );
    session.clear_watches();
    assert!(session.watches().is_empty());
    session.execute_frames(units(1)).unwrap();
    let WatchEntry { id, .. } = session.add_watch(cpu_watch(0, 1)).unwrap();
    assert_eq!(id, 3);
}

#[test]
fn a_step_stops_after_the_watched_write_and_counts_it() {
    let mut session = session();
    let watch = session.add_watch(cpu_watch(0x9000, 1)).unwrap();
    assert_eq!(
        stop(session.execute_steps(Cpu::Main, units(10))),
        (ExecutionUnit::Instructions, 3, watch.id)
    );
    assert_eq!(session.machine().main_cpu().registers.pc, 6);
    assert_eq!(
        session
            .execute_steps(Cpu::Main, units(2))
            .unwrap()
            .value
            .executed,
        2
    );
}

#[test]
fn stepping_the_sub_cpu_ignores_watches_on_main_memory() {
    let mut session = session_in(SessionMode::Headless, vec![0; 0x2000]);
    session.add_watch(cpu_watch(0, 0x10000)).unwrap();
    let step = session.execute_steps(Cpu::Sub, units(20)).unwrap();
    assert_eq!(step.value.registers.pc, 20);
}

#[test]
fn a_tap_and_a_text_count_the_frames_before_the_watch_from_their_start() {
    let a = Key::new(2, 1).unwrap();
    for pressed_late in [false, true] {
        let mut session = session();
        session.execute_frames(units(5)).unwrap();
        let watch = session.add_watch(cpu_watch(0x9001, 1)).unwrap();
        let frame = session.snapshot().frame_count;
        // Text presses the key in its second frame, a tap in its first one.
        let (result, expected) = if pressed_late {
            (stop(session.execute_text("a", units(12))), 1)
        } else {
            let tap = KeyAction::Tap {
                key: a,
                frames: units(3),
            };
            (stop(session.execute_key(tap)), 0)
        };
        assert_eq!(result, (ExecutionUnit::Frames, expected, watch.id));
        assert_eq!(session.snapshot().frame_count - frame, u64::from(expected));
        assert!(!session.machine().key_pressed(a));
    }
}

#[test]
fn frames_run_one_at_a_time_count_the_watch_stop_from_the_first() {
    let mut session = session();
    session.execute_frames(units(1)).unwrap();
    session.add_watch(cpu_watch(0x9001, 1)).unwrap();
    session
        .execute_key(KeyAction::Down(Key::new(2, 1).unwrap()))
        .unwrap();
    let result = session.execute_frames_until(units(4), Some(&|| false));
    assert_eq!(stop(result), (ExecutionUnit::Frames, 0, 1));
}

#[test]
fn checkpoints_are_kept_by_name_up_to_the_capacity() {
    let mut session = session();
    assert!(session.checkpoint("a").is_none());
    let size = session.save_checkpoint("a").unwrap();
    let first = session.checkpoint("a").unwrap().to_vec();
    assert_eq!(first.len(), size);
    assert_eq!(first, session.save_state().unwrap());
    session.execute_frames(units(1)).unwrap();
    for index in 1..CHECKPOINT_CAPACITY {
        session.save_checkpoint(&index.to_string()).unwrap();
    }
    assert!(matches!(
        session.save_checkpoint("b"),
        Err(StateError::Encode(_))
    ));
    assert!(session.checkpoint("b").is_none());
    assert_eq!(session.checkpoint("a").unwrap(), first);
    // A kept name can still be replaced at the capacity.
    session.save_checkpoint("a").unwrap();
    assert_eq!(
        session.checkpoint("a").unwrap(),
        session.save_state().unwrap()
    );
}

#[test]
fn restoring_brings_back_the_guest_and_keeps_the_debugging_state() {
    let mut session = session();
    session.execute_frames(units(1)).unwrap();
    session.save_checkpoint("start").unwrap();
    let saved = session.snapshot();
    session.execute_frames(units(3)).unwrap();
    session.set_volume(Volume::new(25).unwrap()).unwrap();
    let watch = session.add_watch(cpu_watch(0x9001, 1)).unwrap();
    session.start_audio_capture();
    let before = session.snapshot();
    let state = session.checkpoint("start").unwrap().to_vec();
    session.restore_headless(&state, &FsStorage).unwrap();
    let restored = session.snapshot();
    assert_eq!(restored.guest_tick, saved.guest_tick);
    assert_eq!(restored.frame_count, 1);
    assert_eq!(restored.generation, before.generation + 1);
    assert_eq!(restored.volume.percent(), 25);
    assert_eq!(session.watches(), [watch]);
    assert_eq!(session.checkpoint("start").unwrap(), state);
    session.execute_frames(units(1)).unwrap();
    assert!(!session.take_audio_capture().is_empty());
}

#[test]
fn only_headless_sessions_and_their_states_can_be_restored() {
    let mut headless = session();
    let mut paused = session_in(SessionMode::Paused, Vec::new());
    let before = (headless.snapshot(), paused.snapshot());
    let state = headless.save_state().unwrap();
    for (session, state, message) in [
        (
            &mut paused,
            state,
            "only a headless session can restore a state",
        ),
        (
            &mut headless,
            session_in(SessionMode::Paused, Vec::new())
                .save_state()
                .unwrap(),
            "the state was saved by a session that was not headless",
        ),
    ] {
        let error = session.restore_headless(&state, &FsStorage).unwrap_err();
        assert_eq!(error.to_string(), message);
    }
    assert_eq!((headless.snapshot(), paused.snapshot()), before);
}

#[test]
fn a_capture_holds_every_sample_of_the_runs_since_it_started() {
    let mut session = session();
    assert!(session.take_audio_capture().is_empty());
    session.execute_frames(units(1)).unwrap();
    session.start_audio_capture();
    let start = session.machine().tick().value();
    session.execute_frames(units(6)).unwrap();
    let ticks = session.machine().tick().value() - start;
    let expected = ticks as f64 * pc88_app::PCM_RATE_HZ as f64 / pc88_app::GUEST_HZ as f64;
    let samples = session.take_audio_capture();
    assert!(
        (samples.len() as f64 - expected).abs() <= 1.0,
        "{} samples for {expected}",
        samples.len()
    );
    // The capture ended, so later runs are not kept.
    session.execute_frames(units(1)).unwrap();
    assert!(session.take_audio_capture().is_empty());
}

#[test]
fn memory_is_read_as_the_selected_cpu_or_region_sees_it() {
    let mut session = session_in(SessionMode::Headless, vec![0x3e, 0x55, 0x76]);
    session.execute_steps(Cpu::Main, units(3)).unwrap();
    assert_eq!(session.peek_memory(Cpu::Main, None, 1), Some(0x3e));
    assert_eq!(session.peek_memory(Cpu::Main, None, 0x9000), Some(0x41));
    assert_eq!(session.peek_memory(Cpu::Main, None, 0x10000), None);
    assert_eq!(session.peek_memory(Cpu::Sub, None, 1), Some(0x55));
    assert_eq!(session.peek_memory(Cpu::Sub, None, 0x10000), None);
    let ram = Some(MemoryRegion::Ram);
    assert_eq!(session.peek_memory(Cpu::Main, ram, 0x9000), Some(0x41));
    assert_eq!(session.peek_memory(Cpu::Main, ram, 0x10000), None);
    let without_sub = self::session();
    assert_eq!(without_sub.peek_memory(Cpu::Sub, None, 1), None);
    assert!(matches!(
        without_sub.observe_step(Cpu::Sub),
        Err(SessionError::Guest(RunError::MissingSubCpu))
    ));
}

#[test]
fn a_watch_stop_counts_every_frame_since_the_command_started() {
    // Writes to 9001H a few frames after the A key goes down and up again.
    let program = [
        0xf3, // 0000 DI
        0xdb, 0x02, // 0001 IN A,(2)
        0xe6, 0x02, // 0003 AND 2
        0x20, 0xfa, // 0005 JR NZ,0001H
        0xdb, 0x02, // 0007 IN A,(2)
        0xe6, 0x02, // 0009 AND 2
        0x28, 0xfa, // 000B JR Z,0007H
        0x11, 0x00, 0x40, // 000D LD DE,4000H
        0x1b, // 0010 DEC DE
        0x7a, // 0011 LD A,D
        0xb3, // 0012 OR E
        0x20, 0xfb, // 0013 JR NZ,0010H
        0x32, 0x01, 0x90, // 0015 LD (9001H),A
        0x76, // 0018 HALT
    ];
    let start = || {
        let roms = RomSet {
            n88: program.to_vec(),
            ..RomSet::default()
        };
        let mut session = Session::new(
            BootConfig::default(),
            SessionMode::Headless,
            roms,
            Default::default(),
        );
        session.execute_frames(units(1)).unwrap();
        session.add_watch(cpu_watch(0x9001, 1)).unwrap();
        session
    };
    let a = Key::new(2, 1).unwrap();
    let mut session = start();
    session.execute_key(KeyAction::Down(a)).unwrap();
    session.execute_frames(units(20)).unwrap();
    session.execute_key(KeyAction::Up(a)).unwrap();
    let (_, waited, id) = stop(session.execute_frames(units(20)));
    assert!((2..20).contains(&waited), "{waited}");
    let never = || false;
    for interrupt in [None, Some(&never as &dyn Fn() -> bool)] {
        let mut session = start();
        let tap = KeyAction::Tap {
            key: a,
            frames: units(20),
        };
        assert_eq!(
            stop(session.execute_key_until(tap, interrupt)),
            (ExecutionUnit::Frames, 20 + waited, id)
        );
    }
}

#[test]
fn explicit_execution_pauses_a_running_session_and_needs_an_open_one() {
    let mut session = session_in(SessionMode::Running, Vec::new());
    session.execute_steps(Cpu::Main, units(1)).unwrap();
    assert_eq!(session.snapshot().mode, SessionMode::Paused);
    session.set_running(true).unwrap();
    session.execute_frames(units(1)).unwrap();
    assert_eq!(session.snapshot().mode, SessionMode::Paused);
    session.close_media(&FsStorage, false).unwrap();
    assert_eq!(session.execute_frames(units(1)), Err(SessionError::Closing));
}
