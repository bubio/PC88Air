//! The parts of the machine that hosts read and set directly.

use std::num::NonZeroU32;

use pc88_machine::{
    BasicMode, Cpu, EmptyMedia, Key, Machine, MachineProfile, RhythmVoice, RomSet, RunError,
};

fn machine(roms: RomSet) -> Machine {
    Machine::new(
        MachineProfile::default(),
        BasicMode::V2,
        true,
        roms,
        EmptyMedia,
    )
}

#[test]
fn the_built_in_boot_rom_is_recognized() {
    let machine = machine(RomSet::builtin_boot());
    assert!(machine.roms().is_builtin_boot());
    let other = RomSet {
        n88: vec![0x76],
        ..RomSet::default()
    };
    assert!(!other.is_builtin_boot());
}

#[test]
fn keys_stay_pressed_until_they_are_released() {
    let mut machine = machine(RomSet::default());
    let keys = [Key::new(3, 5).unwrap(), Key::new(8, 0).unwrap()];
    for key in keys {
        assert!(!machine.key_pressed(key));
        machine.set_key(key, true);
        assert!(machine.key_pressed(key));
    }
    machine.set_key(keys[0], false);
    assert_eq!(keys.map(|key| machine.key_pressed(key)), [false, true]);
    machine.release_keys();
    assert!(!machine.key_pressed(keys[1]));
    assert_eq!(machine.read_main_port(8), 0xff);
}

#[test]
fn a_rhythm_sample_sounds_when_its_voice_is_keyed() {
    for (loaded, sounds) in [(false, false), (true, true)] {
        let mut machine = machine(RomSet {
            n88: vec![0xf3, 0x76],
            ..RomSet::default()
        });
        if loaded {
            let rate = NonZeroU32::new(44_100).unwrap();
            machine.set_rhythm_sample(RhythmVoice::BassDrum, rate, vec![[8000, 8000]; 400]);
        }
        for (register, value) in [(0x11, 0x3f), (0x18, 0xdf), (0x10, 0x01)] {
            machine.write_main_port(0x44, register);
            machine.write_main_port(0x45, value);
        }
        let mut heard = false;
        machine
            .run_frames(1, |sample| heard |= sample.left != 0)
            .unwrap();
        assert_eq!(heard, sounds);
    }
}

#[test]
fn the_next_instruction_of_each_cpu_is_disassembled() {
    let machine = machine(RomSet {
        n88: vec![0xc3, 0x34, 0x12],
        disk_rom: vec![0x3e, 0x99],
        ..RomSet::default()
    });
    let main = machine.peek_instruction(Cpu::Main).unwrap();
    assert_eq!((main.address, main.bytes), (0, vec![0xc3, 0x34, 0x12]));
    let sub = machine.peek_instruction(Cpu::Sub).unwrap();
    assert_eq!((sub.address, sub.bytes), (0, vec![0x3e, 0x99]));
}

#[test]
fn stepping_a_missing_sub_cpu_explains_the_error() {
    let mut machine = machine(RomSet::default());
    let error = machine.step_cpu(Cpu::Sub, |_| {}).unwrap_err();
    assert_eq!(error, RunError::MissingSubCpu);
    assert_eq!(
        error.to_string(),
        "the disk compatibility route has no sub CPU"
    );
    assert!(RunError::Clock.to_string().contains("guest time"));
}

#[test]
fn glyphs_come_from_a_complete_font_rom_or_the_built_in_font() {
    let mut font: Vec<_> = (0..2048).map(|at| (at / 8 + at % 8) as u8).collect();
    let loaded = machine(RomSet {
        font: font.clone(),
        ..RomSet::default()
    });
    assert_eq!(loaded.glyph_row(0x41, 3), 0x44);
    // Only the lower three bits of the row count.
    assert_eq!(loaded.glyph_row(0x41, 11), 0x44);
    font.pop();
    let incomplete = machine(RomSet {
        font,
        ..RomSet::default()
    });
    let built_in = machine(RomSet::default());
    let rows =
        |machine: &Machine, code| [0, 1, 2, 3, 4, 5, 6, 7].map(|r| machine.glyph_row(code, r));
    assert_eq!(rows(&incomplete, b'A'), rows(&built_in, b'A'));
    assert_ne!(rows(&built_in, b'A'), rows(&built_in, b'B'));
    assert_eq!(rows(&built_in, b' '), [0; 8]);
}

#[test]
fn the_sub_cpu_runs_at_half_the_guest_clock() {
    assert_eq!(pc88_machine::GUEST_HZ, 7_987_248);
    assert_eq!(pc88_machine::SUB_CPU_HZ, 3_993_624);
}
