//! The keys a guest program sees while a session types text or taps a key.

use std::num::NonZeroU32;

use pc88_app::{
    BootConfig, Cpu, Key, KeyAction, MemoryRegion, Session, SessionError, SessionMode, TextProgress,
};
use pc88_machine::{RomSet, RunError};

/// Collects every key it sees pressed at 9000H onwards, one byte per matrix row.
const COLLECT: [u8; 34] = [
    0xf3, // 0000 DI
    0x21, 0x00, 0x90, // 0001 LD HL,9000H
    0x06, 0x0f, // 0004 LD B,0FH
    0x36, 0x00, // 0006 LD (HL),0
    0x23, // 0008 INC HL
    0x10, 0xfb, // 0009 DJNZ 0006H
    0x21, 0x00, 0x90, // 000B LD HL,9000H
    0x01, 0x00, 0x00, // 000E LD BC,0
    0xed, 0x78, // 0011 IN A,(C)
    0x2f, // 0013 CPL
    0xb6, // 0014 OR (HL)
    0x77, // 0015 LD (HL),A
    0x23, // 0016 INC HL
    0x0c, // 0017 INC C
    0x79, // 0018 LD A,C
    0xfe, 0x0f, // 0019 CP 0FH
    0x20, 0xf4, // 001B JR NZ,0011H
    0x18, 0xec, // 001D JR 000BH
    0x00, 0x00, 0x00, // 001F
];

fn session(program: &[u8]) -> Session {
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
    session
}

fn units(count: u32) -> NonZeroU32 {
    NonZeroU32::new(count).unwrap()
}

/// The matrix rows and bits the guest saw, in matrix order.
fn seen(session: &Session) -> Vec<(u8, u8)> {
    (0..15)
        .flat_map(|row| {
            let bits = session
                .peek_memory(
                    Cpu::Main,
                    Some(MemoryRegion::Ram),
                    0x9000 + usize::from(row),
                )
                .unwrap();
            (0..8)
                .filter(move |bit| bits & (1 << bit) != 0)
                .map(move |bit| (row, bit))
        })
        .collect()
}

const SHIFT: (u8, u8) = (8, 6);
const KANA: (u8, u8) = (8, 5);

#[test]
fn each_character_presses_its_key_with_shift_and_kana_as_needed() {
    for (text, keys) in [
        ("a", vec![(2, 1)]),
        ("A", vec![(2, 1), SHIFT]),
        ("7", vec![(6, 7)]),
        ("'", vec![(6, 7), SHIFT]),
        (" ", vec![(9, 6)]),
        ("~", vec![(5, 6), SHIFT]),
        ("\n", vec![(1, 7)]),
        ("\t", vec![(10, 0)]),
        ("ｱ", vec![(6, 3), KANA]),
        ("ｧ", vec![(6, 3), KANA, SHIFT]),
        ("ﾟ", vec![(5, 3), KANA]),
    ] {
        let mut session = session(&COLLECT);
        let typed = session.execute_text(text, units(100)).unwrap().value;
        assert_eq!(
            typed,
            TextProgress {
                frames: 12,
                complete: true
            },
            "{text:?}"
        );
        let mut expected = keys;
        expected.sort_unstable();
        assert_eq!(seen(&session), expected, "{text:?}");
    }
}

#[test]
fn characters_without_a_key_are_skipped_whole() {
    // The second byte of 表 is that of a backslash, and 熙 is in the high range.
    let mut session = session(&COLLECT);
    let typed = session
        .execute_text("表熙\u{1}\u{7f}a", units(100))
        .unwrap()
        .value;
    assert_eq!((typed.frames, typed.complete), (12, true));
    assert_eq!(seen(&session), [(2, 1)]);
}

#[test]
fn the_frame_budget_decides_how_many_characters_are_typed() {
    for (budget, frames, complete, keys) in [
        (1, 1, false, vec![SHIFT]),
        (12, 12, false, vec![(2, 1), SHIFT]),
        (13, 13, false, vec![(2, 1), SHIFT]),
        (14, 14, false, vec![(2, 1), (2, 2), SHIFT]),
        (24, 24, true, vec![(2, 1), (2, 2), SHIFT]),
        (99, 24, true, vec![(2, 1), (2, 2), SHIFT]),
    ] {
        let mut session = session(&COLLECT);
        let typed = session.execute_text("AB", units(budget)).unwrap().value;
        assert_eq!((typed.frames, typed.complete), (frames, complete));
        assert_eq!(seen(&session), keys, "{budget} frames");
    }
}

/// Counts polls that see A at 9010H and polls that see Shift at 9012H.
const COUNT: [u8; 45] = [
    0xf3, // 0000 DI
    0x21, 0x00, 0x00, // 0001 LD HL,0
    0x22, 0x10, 0x90, // 0004 LD (9010H),HL
    0x22, 0x12, 0x90, // 0007 LD (9012H),HL
    0xdb, 0x02, // 000A IN A,(2)
    0xe6, 0x02, // 000C AND 2
    0x20, 0x07, // 000E JR NZ,0017H
    0x2a, 0x10, 0x90, // 0010 LD HL,(9010H)
    0x23, // 0013 INC HL
    0x22, 0x10, 0x90, // 0014 LD (9010H),HL
    0xdb, 0x08, // 0017 IN A,(8)
    0xe6, 0x40, // 0019 AND 40H
    0x20, 0xed, // 001B JR NZ,000AH
    0x2a, 0x12, 0x90, // 001D LD HL,(9012H)
    0x23, // 0020 INC HL
    0x22, 0x12, 0x90, // 0021 LD (9012H),HL
    0x18, 0xe4, // 0024 JR 000AH
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
];

/// How long the guest saw A and Shift, in frames of holding both.
fn held(budget: u32) -> (f64, f64) {
    let count = |session: &Session, address| {
        let byte = |address| {
            session
                .peek_memory(Cpu::Main, None, address)
                .map(u16::from)
                .unwrap()
        };
        f64::from(byte(address) | byte(address + 1) << 8)
    };
    let mut both = session(&COUNT);
    for (row, bit) in [(2, 1), SHIFT] {
        both.set_guest_key(Key::new(row, bit).unwrap(), true)
            .unwrap();
    }
    both.execute_frames(units(4)).unwrap();
    let frame = count(&both, 0x9010) / 4.0;
    let mut typing = session(&COUNT);
    typing.execute_text("A", units(budget)).unwrap();
    (
        count(&typing, 0x9010) / frame,
        count(&typing, 0x9012) / frame,
    )
}

#[test]
fn a_character_holds_its_key_for_nine_frames_inside_eleven_of_shift() {
    let (key, shift) = held(12);
    assert!((key - 9.0).abs() < 0.1, "{key}");
    // Polls that see only Shift are shorter, so its count runs a little higher.
    assert!((11.0..12.0).contains(&shift), "{shift}");
    assert_eq!(held(11), (key, shift));
    assert!((held(10).0 - key).abs() < 0.01);
    assert!(held(10).1 < shift - 0.9);
    assert!(held(9).0 < key - 0.9);
}

#[test]
fn a_tap_holds_the_key_for_its_frames_and_then_waits_as_long() {
    let a = Key::new(2, 1).unwrap();
    let mut session = session(&COLLECT);
    let before = session.snapshot().frame_count;
    let tap = |frames| KeyAction::Tap {
        key: a,
        frames: units(frames),
    };
    assert_eq!(session.execute_key(tap(3)).unwrap().value, 6);
    assert_eq!(session.snapshot().frame_count - before, 6);
    assert_eq!(seen(&session), [(2, 1)]);
    assert!(!session.machine().key_pressed(a));
    assert_eq!(
        session.execute_key(tap(u32::MAX)),
        Err(SessionError::Guest(RunError::Clock))
    );
    session.execute_key(KeyAction::Down(a)).unwrap();
    assert!(session.machine().key_pressed(a));
    session.execute_key(KeyAction::Up(a)).unwrap();
    assert!(!session.machine().key_pressed(a));
}
