use pc88_machine::{
    BasicMode, Cpu, CpuClock, EmptyMedia, GuestTick, Machine, MachineProfile, RomSet,
};

fn new(main: &[u8], sub: &[u8], clock: CpuClock) -> Machine {
    with_basic(main, sub, clock, BasicMode::V2)
}

fn with_basic(main: &[u8], sub: &[u8], clock: CpuClock, basic: BasicMode) -> Machine {
    let profile = MachineProfile {
        main_cpu_clock: clock,
        ..MachineProfile::default()
    };
    let roms = RomSet {
        n88: main.to_vec(),
        n80: main.to_vec(),
        disk_rom: sub.to_vec(),
        ..RomSet::default()
    };
    Machine::new(profile, basic, true, roms, EmptyMedia)
}

#[test]
fn fa_cold_start_uses_the_reference_registers_for_both_cpus() {
    let machine = new(&[0x76], &[0x76], CpuClock::Mhz4);
    for cpu in [machine.main_cpu(), machine.sub_cpu().unwrap()] {
        let regs = cpu.registers;
        assert_eq!(
            (regs.af, regs.sp, regs.ix, regs.iy),
            (0x0040, 0, 0xffff, 0xffff)
        );
        assert_eq!((regs.pc, regs.i, regs.r), (0, 0, 0));
        assert!(!cpu.iff1 && !cpu.iff2);
    }
}

#[test]
fn n_basic_bootstrap_switches_from_n88_rom_to_n80_rom() {
    for main_cpu_clock in [CpuClock::Mhz4, CpuClock::Mhz8] {
        let profile = MachineProfile {
            main_cpu_clock,
            ..MachineProfile::default()
        };
        let roms = RomSet {
            n88: vec![0x3e, 0x1d, 0xd3, 0x31, 0],
            n80: vec![0, 0, 0, 0, 0x76],
            ..RomSet::default()
        };
        let mut machine = Machine::new(profile, BasicMode::N, true, roms, EmptyMedia);
        assert_eq!(machine.read_main_memory(0), 0x3e);
        machine.step_cpu(Cpu::Main, |_| {}).unwrap();
        machine.step_cpu(Cpu::Main, |_| {}).unwrap();
        assert_eq!(machine.read_main_memory(4), 0x76);
        machine.step_cpu(Cpu::Main, |_| {}).unwrap();
        assert!(machine.main_cpu().halted());
    }
}

#[test]
fn a_suspended_memory_write_commits_once_at_the_boundary() {
    let mut machine = new(&[0x3e, 0xa5, 0x32, 0x00, 0x90, 0x76], &[], CpuClock::Mhz4);
    machine.write_main_memory(0x9000, 0x12);
    machine.run_until(GuestTick::new(39), |_| {}).unwrap();
    assert_eq!(machine.read_main_memory(0x9000), 0x12);
    machine.step_cpu(Cpu::Main, |_| {}).unwrap();
    assert_eq!(machine.tick().value(), 40);
    assert_eq!(machine.read_main_memory(0x9000), 0xa5);
    machine.write_main_memory(0x9000, 0x56);
    machine.step_cpu(Cpu::Main, |_| {}).unwrap();
    assert_eq!(machine.read_main_memory(0x9000), 0x56);
    assert!(machine.main_cpu().halted());
}

#[test]
fn simultaneous_pio_write_is_visible_to_sub_in_at_the_same_tick() {
    let mut machine = new(
        &[0x3e, 0xa5, 0xd3, 0xfd, 0x76],
        &[0x3e, 0, 0xdb, 0xfc, 0x76],
        CpuClock::Mhz4,
    );
    machine.write_main_port(0xff, 0x99);
    machine.write_sub_port(0xff, 0x92);
    machine.run_until(GuestTick::new(35), |_| {}).unwrap();
    assert_eq!(machine.sub_cpu().unwrap().registers.af >> 8, 0);
    machine.run_until(GuestTick::new(36), |_| {}).unwrap();
    assert_eq!(machine.sub_cpu().unwrap().registers.af >> 8, 0xa5);
}

#[test]
fn prefixed_instructions_and_status_polls_match_interleaved_execution() {
    for clock in [CpuClock::Mhz4, CpuClock::Mhz8] {
        let start = || {
            // Main alternates PIO writes with CRTC and keyboard reads. Sub
            // polls the FDC during a seek and samples the peer's PIO latch.
            let mut machine = new(
                &[0xdb, 0x51, 0xcb, 0x07, 0xd3, 0xfd, 0xdb, 0x00, 0x18, 0xf6],
                &[0xdb, 0xfa, 0x47, 0xcb, 0x40, 0xdb, 0xfc, 0x18, 0xf7],
                clock,
            );
            machine.write_main_port(0xff, 0x99);
            machine.write_sub_port(0xff, 0x92);
            for byte in [0x0f, 0, 1] {
                machine.write_sub_port(0xfb, byte);
            }
            machine
        };
        let (mut stepped, mut ahead) = (start(), start());
        let (mut expected, mut actual) = (Vec::new(), Vec::new());
        for checkpoint in [137, 8191, 144_134, 160_000] {
            while stepped.tick().value() < checkpoint {
                stepped.step_cpu(Cpu::Main, |s| expected.push(s)).unwrap();
            }
            ahead.run_until(stepped.tick(), |s| actual.push(s)).unwrap();
            assert_eq!(ahead.main_cpu().registers, stepped.main_cpu().registers);
            assert_eq!(
                ahead.sub_cpu().unwrap().registers,
                stepped.sub_cpu().unwrap().registers
            );
            assert_eq!(ahead.sub_irq(), stepped.sub_irq());
            assert_eq!(ahead.drive_activity(0), stepped.drive_activity(0));
            assert_eq!(ahead.latest_frame(), stepped.latest_frame());
            assert_eq!(actual, expected);
        }
    }
}

#[test]
fn low_memory_waits_match_single_ticks_across_the_graphics_boundary() {
    for basic in [BasicMode::V1Hard, BasicMode::V2] {
        for main_cpu_clock in [CpuClock::Mhz4, CpuClock::Mhz8] {
            for memory_wait in [false, true] {
                let start = || {
                    // LD HL,(BFFFh) reads the last low RAM byte and the
                    // first byte in the selected graphics plane.
                    let mut machine = Machine::new(
                        MachineProfile {
                            main_cpu_clock,
                            memory_wait,
                            ..MachineProfile::default()
                        },
                        basic,
                        true,
                        RomSet {
                            n88: vec![0x2a, 0xff, 0xbf, 0x18, 0xfb],
                            ..RomSet::default()
                        },
                        EmptyMedia,
                    );
                    machine.write_main_port(0x5c, 0);
                    machine.write_main_memory(0xbfff, 0x34);
                    machine.write_main_memory(0xc000, 0x12);
                    machine
                };
                let (mut fast, mut reference) = (start(), start());
                for tick in [47, 159, 555, 1251, 4096] {
                    fast.run_until(GuestTick::new(tick), |_| {}).unwrap();
                    while reference.tick().value() < tick {
                        let next = GuestTick::new(reference.tick().value() + 1);
                        reference.run_until(next, |_| {}).unwrap();
                    }
                    assert_eq!(fast.main_cpu().registers, reference.main_cpu().registers);
                    assert_eq!(fast.main_cpu().t_states(), reference.main_cpu().t_states());
                }
                assert_eq!(fast.main_cpu().registers.hl, 0x1234);
            }
        }
    }
}

#[test]
fn a_seek_started_by_the_sub_cpu_recovers_the_previous_bus_step() {
    for clock in [CpuClock::Mhz4, CpuClock::Mhz8] {
        let start = || {
            // Main runs a read-only loop while sub starts a seek and polls
            // status. Only the last byte starts the motion of the drive.
            new(
                &[0x23, 0x7c, 0xb5, 0x18, 0xfb],
                &[
                    0x3e, 0x0f, 0xd3, 0xfb, 0xaf, 0xd3, 0xfb, 0x3c, 0xd3, 0xfb, 0xdb, 0xfa, 0x47,
                    0x18, 0xfb,
                ],
                clock,
            )
        };
        let mut reference = start();
        for target in [30, 66, 97, 108, 129, 169, 257, 511, 1000, 8192, 40000] {
            let mut fast = start();
            while reference.tick().value() < target {
                reference.step_cpu(Cpu::Main, |_| {}).unwrap();
            }
            fast.run_until(reference.tick(), |_| {}).unwrap();
            assert_eq!(
                fast.drive_activity(0),
                reference.drive_activity(0),
                "{clock:?} {target}"
            );
            assert_eq!(fast.sub_irq(), reference.sub_irq());
            assert_eq!(fast.main_cpu().registers, reference.main_cpu().registers);
            assert_eq!(
                fast.sub_cpu().unwrap().registers,
                reference.sub_cpu().unwrap().registers
            );
        }
        assert!(reference.drive_activity(0));
        let mut fast = start();
        fast.run_until(reference.tick(), |_| {}).unwrap();
        // Baseline 0f62f15: stepping flushes the devices at additional
        // instruction boundaries. Preserve the last activity tick of each API.
        let (continuous, stepped) = match clock {
            CpuClock::Mhz4 => (32084, 32084),
            CpuClock::Mhz8 => (32085, 32090),
        };
        for (machine, last) in [(&mut fast, continuous), (&mut reference, stepped)] {
            let off = last + pc88_machine::GUEST_HZ / 8;
            machine
                .advance_devices(GuestTick::new(off - 1), |_| {})
                .unwrap();
            assert!(machine.drive_activity(0));
            machine
                .advance_devices(GuestTick::new(off), |_| {})
                .unwrap();
            assert!(!machine.drive_activity(0));
        }
    }
}

#[test]
fn pio_poll_loop_exits_on_the_same_read_as_individual_cycles() {
    for clock in [CpuClock::Mhz4, CpuClock::Mhz8] {
        let start = || {
            // Main waits for bit 0. Sub signals it through the crossed nibbles
            // of port C after a DJNZ delay spanning several scanlines.
            let mut machine = new(
                &[0xdb, 0xfe, 0xcb, 0x47, 0x28, 0xfa, 0x76],
                &[0x06, 100, 0x10, 0xfe, 0x3e, 0x10, 0xd3, 0xfe, 0x76],
                clock,
            );
            machine.write_main_port(0xff, 0x9b);
            machine.write_sub_port(0xff, 0x92);
            machine
        };
        let (mut fast, mut reference) = (start(), start());
        for target in [2000, 2640, 2700, 2800, 4096] {
            fast.run_until(GuestTick::new(target), |_| {}).unwrap();
            while reference.tick().value() < target {
                let tick = GuestTick::new(reference.tick().value() + 1);
                reference.run_until(tick, |_| {}).unwrap();
            }
            assert_eq!(fast.main_cpu().registers, reference.main_cpu().registers);
            assert_eq!(fast.main_cpu().t_states(), reference.main_cpu().t_states());
            assert_eq!(fast.main_cpu().halted(), reference.main_cpu().halted());
            if target == 2000 {
                assert!(!fast.main_cpu().halted());
            }
        }
        assert!(fast.main_cpu().halted());
        assert_eq!(fast.main_cpu().registers.af >> 8, 1);
    }
}

#[test]
fn keyboard_loops_match_individual_cycles_across_key_changes() {
    let key = pc88_machine::Key::new(3, 2).unwrap();
    // A direct IN, a register-addressed IN, an intervening memory update
    // and a loop that tests the changing refresh counter for its exit.
    let programs: &[&[u8]] = &[
        &[0xdb, 3, 0xcb, 0x57, 0x20, 0xfa, 0x76],
        &[0x0e, 3, 0xed, 0x58, 0xcb, 0x53, 0x20, 0xfa, 0x76],
        &[0x21, 0, 0x90, 0xdb, 3, 0x34, 0xaf, 0x18, 0xfa],
        &[
            0xdb, 3, 0xed, 0x5f, 0xfe, 0x3f, 0x28, 3, 0xaf, 0x18, 0xf5, 0x76,
        ],
    ];
    for clock in [CpuClock::Mhz4, CpuClock::Mhz8] {
        for program in programs {
            let start = || new(program, &[0xdb, 0xfa, 0x18, 0xfc], clock);
            let (mut fast, mut reference) = (start(), start());
            let (mut actual, mut expected) = (Vec::new(), Vec::new());
            for target in [555, 4097, 16384, 32767] {
                let until = GuestTick::new(target);
                fast.run_until(until, |s| actual.push(s)).unwrap();
                while reference.tick() < until {
                    let next = GuestTick::new(reference.tick().value() + 1);
                    reference.run_until(next, |s| expected.push(s)).unwrap();
                }
                assert_eq!(fast.main_cpu().registers, reference.main_cpu().registers);
                assert_eq!(fast.main_cpu().halted(), reference.main_cpu().halted());
                assert_eq!(fast.main_cpu().t_states(), reference.main_cpu().t_states());
                assert_eq!(
                    fast.peek_main_memory(0x9000),
                    reference.peek_main_memory(0x9000)
                );
                assert_eq!(
                    fast.sub_cpu().unwrap().registers,
                    reference.sub_cpu().unwrap().registers
                );
                assert_eq!(actual, expected);
                fast.set_key(key, target == 16384);
                reference.set_key(key, target == 16384);
            }
        }
    }
}

#[test]
fn fast_cpu_wait_does_not_speed_up_sub_cpu_or_crtc() {
    for (clock, main_end) in [(CpuClock::Mhz4, 8), (CpuClock::Mhz8, 5)] {
        let mut machine = new(&[0x76], &[0x76], clock);
        machine.step_cpu(Cpu::Main, |_| {}).unwrap();
        assert_eq!(machine.tick().value(), main_end);
        machine.run_until(GuestTick::new(8), |_| {}).unwrap();
        assert!(machine.sub_cpu().unwrap().halted());
        machine.run_frames(1, |_| {}).unwrap();
        assert_eq!(machine.tick().value(), 144_134);
    }
}

#[test]
fn disk_devices_complete_a_seek_while_both_cpus_are_halted() {
    let mut machine = new(&[0x76], &[0x76], CpuClock::Mhz4);
    machine.run_until(GuestTick::new(8), |_| {}).unwrap();
    for byte in [0x0f, 0, 1] {
        machine.write_sub_port(0xfb, byte);
    }
    assert!(!machine.sub_irq());
    machine.run_until(GuestTick::new(150_000), |_| {}).unwrap();
    assert!(machine.sub_irq());
    assert!(machine.main_cpu().halted());
    assert!(machine.sub_cpu().unwrap().halted());
}

#[test]
fn disk_firmware_receives_seek_irq_at_halt_without_losing_sense_status() {
    let mut machine = new(
        &[0x76],
        &[
            0xfb, 0x01, 0, 8, 0x0b, 0x78, 0xb1, 0x20, 0xfb, 0x76, 0x3e, 0x5a, 0x32, 0, 0x40, 0x76,
        ],
        CpuClock::Mhz4,
    );
    for byte in [0x0f, 0, 1] {
        machine.write_sub_port(0xfb, byte);
    }
    machine.run_until(GuestTick::new(40_000), |_| {}).unwrap();
    assert!(machine.sub_irq());
    assert!(machine.sub_cpu().unwrap().iff1);
    assert!(!machine.sub_cpu().unwrap().halted());
    machine.run_until(GuestTick::new(115_000), |_| {}).unwrap();
    assert_eq!(machine.read_sub_memory(0x4000), 0x5a);
    assert!(!machine.sub_irq());
    machine.write_sub_port(0xfb, 8);
    assert_eq!(machine.read_sub_port(0xfb), 0x68);
    assert_eq!(machine.read_sub_port(0xfb), 0);
}

#[test]
fn retrace_text_dma_fetches_without_holding_the_main_bus() {
    for (basic, fetch_ticks) in [
        (BasicMode::V2, 8),
        (BasicMode::V1Hard, 8),
        (BasicMode::V1Soft, 10),
        (BasicMode::N, 10),
    ] {
        let mut machine = with_basic(&[0x76], &[0x76], CpuClock::Mhz4, basic);
        for (port, value) in [(0x64, 0), (0x64, 0xf0), (0x65, 1), (0x65, 0x80), (0x68, 4)] {
            machine.write_main_port(port, value);
        }
        machine.write_main_memory(0xf000, 0xc3);
        let retrace = 128_692;
        machine
            .advance_devices(GuestTick::new(retrace - fetch_ticks), |_| {})
            .unwrap();
        machine.run_until(GuestTick::new(retrace), |_| {}).unwrap();
        assert_eq!(machine.text_dma_bytes(), [0xc3]);
        assert!(machine.main_cpu().halted(), "{basic:?}");
        assert!(machine.sub_cpu().unwrap().halted());
    }
}

#[test]
fn text_dma_precedes_a_simultaneous_cpu_write() {
    let retrace = 128_692;
    for (clock, period, write_ticks) in [(CpuClock::Mhz4, 16, 26), (CpuClock::Mhz8, 8, 17)] {
        for offset in [-1_i64, 0, 1] {
            // LD (F001h),A follows the first fetch and races the second.
            let mut machine = new(&[0x32, 1, 0xf0, 0x76], &[0x76], clock);
            for (port, value) in [(0x64, 0), (0x64, 0xf0), (0x65, 63), (0x65, 0x80), (0x68, 4)] {
                machine.write_main_port(port, value);
            }
            machine.write_main_memory(0xf001, 0x5a);
            let start = retrace + period - write_ticks + offset;
            machine
                .advance_devices(GuestTick::new(start as u64), |_| {})
                .unwrap();
            machine.run_until(GuestTick::new(130_000), |_| {}).unwrap();
            assert_eq!(machine.read_main_memory(0xf001), 0);
            assert_eq!(machine.text_dma_bytes().len(), 64);
            assert_eq!(
                machine.text_dma_bytes()[1],
                if offset < 0 { 0 } else { 0x5a },
                "{clock:?} {offset}"
            );
        }
    }
}

#[test]
fn text_dma_holds_the_bus_at_row_start_with_a_short_final_row() {
    for (basic, clock, fetch_ticks, row_hold, tail_hold, stop) in [
        (BasicMode::V1Soft, CpuClock::Mhz4, 10, 960, 16, None),
        (BasicMode::N, CpuClock::Mhz8, 5, 600, 10, None),
        (BasicMode::V1Hard, CpuClock::Mhz4, 8, 0, 0, None),
        (BasicMode::V2, CpuClock::Mhz8, 5, 0, 0, None),
        (BasicMode::V1Soft, CpuClock::Mhz4, 10, 0, 0, Some(0x51)),
        (BasicMode::N, CpuClock::Mhz8, 5, 0, 0, Some(0x68)),
    ] {
        for (row_edge, hold) in [(144_134, row_hold), (149_282, tail_hold), (154_430, 0)] {
            let mut machine = with_basic(&[0x76], &[0x76], clock, basic);
            for (port, value) in [
                (0x64, 0),
                (0x64, 0xf0),
                (0x65, 121),
                (0x65, 0x80),
                (0x68, 4),
                (0x51, 0x20),
            ] {
                machine.write_main_port(port, value);
            }
            if let Some(port) = stop {
                machine
                    .advance_devices(GuestTick::new(140_000), |_| {})
                    .unwrap();
                assert_eq!(machine.text_dma_bytes().len(), 122);
                machine.write_main_port(port, 0);
            }
            machine
                .advance_devices(GuestTick::new(row_edge - fetch_ticks), |_| {})
                .unwrap();
            machine.step_cpu(Cpu::Main, |_| {}).unwrap();
            assert_eq!(
                machine.tick().value(),
                row_edge + hold,
                "{basic:?} {clock:?} row {row_edge}"
            );
            assert!(machine.main_cpu().halted());
        }
    }
}

#[test]
fn rewriting_port_32_unmasked_does_not_request_a_held_sound_irq_again() {
    // IM 1, A = 0, EI, HALT; the handler at 38h rewrites port 32 with SINTM
    // still clear, reopens every level at E4 and halts with the timer flag set.
    let mut rom = vec![0xed, 0x56, 0xaf, 0xfb, 0x76];
    rom.resize(0x38, 0);
    rom.extend([0xd3, 0x32, 0x3e, 0x08, 0xd3, 0xe4, 0x76]);
    let mut machine = new(&rom, &[], CpuClock::Mhz4);
    machine.write_main_port(0x32, 0);
    for (register, value) in [(0x29, 0x03), (0x24, 0xff), (0x25, 0x03), (0x27, 0x05)] {
        machine.write_main_port(0x44, register);
        machine.write_main_port(0x45, value);
    }
    machine.run_until(GuestTick::new(100_000), |_| {}).unwrap();
    assert_eq!(machine.main_cpu().registers.pc, 0x3f);
    assert!(machine.main_cpu().halted());
    assert_eq!(machine.pending_main_irq(), None);
}

#[test]
fn a_retrace_irq_is_sampled_after_the_halt_fetch_commits() {
    let mut machine = new(&[0xed, 0x56, 0xfb, 0x00, 0x76], &[], CpuClock::Mhz4);
    machine.write_main_port(0x51, 0x43);
    machine.write_main_port(0xe6, 2);
    let retrace = 128_692;
    machine.advance_devices(GuestTick::new(4), |_| {}).unwrap();
    machine.run_until(GuestTick::new(retrace), |_| {}).unwrap();
    assert_eq!(
        machine.pending_main_irq(),
        Some(pc88_irq::Source::VerticalRetrace)
    );
    assert!(machine.main_cpu().halted());
    machine.step_cpu(Cpu::Main, |_| {}).unwrap();
    assert_eq!(machine.main_cpu().registers.pc, 0x38);
    assert_eq!(machine.pending_main_irq(), None);
}
