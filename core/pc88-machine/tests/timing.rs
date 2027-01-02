use pc88_machine::{
    BasicMode, Cpu, CpuClock, EmptyMedia, GuestTick, Machine, MachineProfile, Media, MediaError,
    MemoryRegion, Registers, RomSet, Sector, SectorId, Track, WatchSpace, WriteWatch,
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
    for (clock, status) in [CpuClock::Mhz4, CpuClock::Mhz8]
        .into_iter()
        .flat_map(|clock| [0x40, 0x44, 0x51].map(|status| (clock, status)))
    {
        let start = || {
            // Main alternates PIO writes with status and keyboard reads. Sub
            // polls the FDC during a seek and samples the peer's PIO latch.
            let mut machine = new(
                &[0xdb, status, 0xcb, 0x07, 0xd3, 0xfd, 0xdb, 0x00, 0x18, 0xf6],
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
fn a_seek_started_by_the_sub_cpu_is_active_until_it_ends() {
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
        // The tick at which the seek ends, however the devices got there.
        let mut single = start();
        let mut last = 0;
        let mut was_busy = false;
        while !was_busy || single.drive_busy(0) {
            was_busy = single.drive_busy(0);
            last += 1;
            single.run_until(GuestTick::new(last), |_| {}).unwrap();
        }
        for machine in [&mut fast, &mut reference] {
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
fn sub_halt_refresh_and_seek_wakeup_match_interleaved_execution() {
    for clock in [CpuClock::Mhz4, CpuClock::Mhz8] {
        let start = || {
            // LD A,FEh; LD R,A; EI; HALT; INC DE; HALT.
            let mut machine = new(
                &[0x00, 0x18, 0xfd],
                &[0x3e, 0xfe, 0xed, 0x4f, 0xfb, 0x76, 0x13, 0x76],
                clock,
            );
            for byte in [0x0f, 0, 1] {
                machine.write_sub_port(0xfb, byte);
            }
            machine
        };
        let (mut stepped, mut ahead) = (start(), start());
        for checkpoint in [100, 113, 1191, 8191, 40_000] {
            while stepped.tick().value() < checkpoint {
                stepped.step_cpu(Cpu::Main, |_| {}).unwrap();
            }
            ahead.run_until(stepped.tick(), |_| {}).unwrap();
            let expected = stepped.sub_cpu().unwrap();
            let actual = ahead.sub_cpu().unwrap();
            assert_eq!(actual.registers, expected.registers);
            assert_eq!(actual.t_states(), expected.t_states());
            assert_eq!(actual.halted(), expected.halted());
            assert_eq!(ahead.sub_irq(), stepped.sub_irq());
        }
        assert_eq!(ahead.sub_cpu().unwrap().registers.de, 1);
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
    assert!(machine.sub_irq());
    machine.write_sub_port(0xfb, 8);
    assert!(!machine.sub_irq());
    assert_eq!(machine.read_sub_port(0xfb), 0x68);
    assert_eq!(machine.read_sub_port(0xfb), 0);
}

#[test]
fn a_sub_cpu_countdown_sees_every_pio_change_on_the_same_read() {
    // Count down B while port C stays the same, and count the timeouts in L.
    // On a change, add R to H, which tells the reads apart.
    let wait = [
        0x3e, 0x9b, 0xd3, 0xff, // all ports are inputs
        0x06, 0x00, // LD B,0
        0xdb, 0xfe, 0xba, 0x20, 0x06, // IN A,(FEh) / CP D / JR NZ,changed
        0x05, 0x20, 0xf8, 0x2c, 0x18, 0xf3, // DEC B / JR NZ / INC L / JR
        0x57, 0xed, 0x5f, 0x84, 0x67, // LD D,A / LD A,R / ADD A,H / LD H,A
        0xdd, 0x23, // INC IX
    ];
    let on_change: [&[u8]; 3] = [
        &[0x18, 0xea],
        // Write and read back memory.
        &[
            0x7c, 0x32, 0x00, 0x50, 0x3a, 0x00, 0x50, 0x67, 0x18, 0xe2, // via (5000h)
        ],
        // Recalibrate a drive and wait for its interrupt.
        &[
            0x3e, 0x07, 0xd3, 0xfb, 0xaf, 0xd3, 0xfb, 0xfb, 0x76, 0x3e, 0x08, 0xd3, 0xfb, 0xdb,
            0xfb, 0xdb, 0xfb, 0xf3, 0x18, 0xd8,
        ],
    ];
    // Between the changes, the main CPU leaves the PIO alone or reads it.
    let between: [&[u8]; 3] = [&[], &[0xdb, 0xfe], &[0xdb, 0xfd, 0x32, 0x00, 0x90]];
    // Count the reads in memory instead, and add the count to E on a change.
    let count_reads = vec![
        0x3e, 0x9b, 0xd3, 0xff, 0x21, 0x01, 0x50, // LD HL,5001h
        0x34, 0xdb, 0xfe, 0xba, 0x28, 0xfa, // INC (HL) / IN A,(FEh) / CP D / JR Z
        0x57, 0x7e, 0x83, 0x5f, // LD D,A / LD A,(HL) / ADD A,E / LD E,A
        0xdd, 0x23, 0x18, 0xf2, // INC IX / JR
    ];
    let subs = on_change.map(|on_change| [&wait[..], on_change].concat());
    for (sub, minimum) in subs.into_iter().chain([count_reads]).zip([5, 5, 2, 5]) {
        for between in between {
            for (outer, inner) in [(1, 3), (1, 200), (9, 0)] {
                let mut main = vec![0x3e, 0x80, 0xd3, 0xff]; // all ports are outputs
                main.extend([0x14, 0x7a, 0xd3, 0xfe]); // INC D / LD A,D / OUT (FEh),A
                main.extend(between);
                main.extend([0x0e, outer, 0x06, inner, 0x10, 0xfe, 0x0d, 0x20, 0xf9]);
                main.extend([0x18, (4 - (main.len() as i32 + 2)) as u8]);
                for clock in [CpuClock::Mhz4, CpuClock::Mhz8] {
                    let machine = assert_matches_single_steps(
                        &main,
                        &sub,
                        clock,
                        BasicMode::V2,
                        &[],
                        &[9_999, 60_000, 400_000],
                    );
                    let changes = machine.sub_cpu().unwrap().registers.ix;
                    assert!(changes >= minimum, "{changes} {outer} {inner}");
                }
            }
        }
    }
}

#[test]
fn an_irq_raised_before_the_sub_cpu_halts_wakes_it_at_once() {
    // DISK.ROM waits for a command with EI / HALT. The IRQ may already be up
    // when the CPU, running ahead, reaches the HALT.
    let main = [0x23, 0x18, 0xfd]; // INC HL / JR
    for delay in [1, 40, 160] {
        let sub = [
            &[0x31, 0x00, 0x60, 0x3e, 0x07, 0xd3, 0xfb, 0xaf, 0xd3, 0xfb][..], // recalibrate
            &[0x06, delay, 0x10, 0xfe, 0x23, 0x23],                            // wait
            &[0xfb, 0x76, 0x13],                                               // EI / HALT / INC DE
            &[0x3e, 0x08, 0xd3, 0xfb, 0xdb, 0xfb, 0xdb, 0xfb],                 // sense interrupt
            &[0xf3, 0x18, 0xe3],                                               // DI / JR
        ]
        .concat();
        for clock in [CpuClock::Mhz4, CpuClock::Mhz8] {
            let machine = assert_matches_single_steps(
                &main,
                &sub,
                clock,
                BasicMode::V2,
                &[],
                &[9_999, 60_000, 200_000],
            );
            assert!(machine.sub_cpu().unwrap().registers.de > 3, "{delay}");
        }
    }
}

/// Accepts any format, of a disk in either drive.
struct Formattable;

impl Media for Formattable {
    fn ready(&self, _: u8) -> bool {
        true
    }
    fn write_protected(&self, _: u8) -> bool {
        false
    }
    fn sector_count(&self, _: Track) -> usize {
        0
    }
    fn sector(&self, _: Track, _: usize) -> Option<Sector<'_>> {
        None
    }
    fn write_sector(&mut self, _: Track, _: usize, _: &[u8], _: bool) -> Result<(), MediaError> {
        Err(MediaError::MissingSector)
    }
    fn format_track(&mut self, _: Track, _: &[SectorId], _: u8) -> Result<(), MediaError> {
        Ok(())
    }
}

#[test]
fn one_result_irq_ends_every_halt_until_the_result_is_read() {
    // 摩訶迦羅 formats its player disk like this. It feeds WRITE ID a byte per
    // interrupt, sees the execution bit drop on the result's interrupt, and
    // then does EI / HALT once more before it reads the result.
    let mut sub = vec![
        0x31, 0x00, 0x60, 0x21, 0x40, 0x00, // LD SP,6000h / LD HL,0040h
        0x01, 0xfb, 0x06, 0xed, 0xb3, // LD BC,06FBh / OTIR (command)
        0xfb, 0x76, 0xdb, 0xfa, 0xe6, 0x20, // EI / HALT / IN A,(FAh) / AND 20h
        0x28, 0x04, 0xed, 0xa3, 0x18, 0xf4, // JR Z,done / OUTI / JR
        0xfb, 0x76, 0xf3, // done: EI / HALT / DI
        0x21, 0x00, 0x40, 0x01, 0xfb, 0x07, 0xed, 0xb2, // read seven result bytes
        0xfb, 0x76, 0x3e, 0x5a, 0x32, 0x20, 0x40, 0x76, // the line is down again
    ];
    sub.resize(0x40, 0);
    sub.extend([0x4d, 0x00, 0x01, 0x02, 0x36, 0xe5]); // two sectors of N = 1
    sub.extend([0, 0, 1, 1, 0, 0, 2, 1]);
    let roms = RomSet {
        n88: vec![0x76],
        disk_rom: sub,
        ..RomSet::default()
    };
    let profile = MachineProfile::default();
    let mut machine = Machine::new(profile, BasicMode::V2, true, roms, Formattable);
    machine.write_sub_memory(0x4006, 0xff);
    machine.write_sub_memory(0x4020, 0);
    machine.run_until(GuestTick::new(40_000), |_| {}).unwrap();

    let result: Vec<u8> = (0..7)
        .map(|i| machine.read_sub_memory(0x4000 + i))
        .collect();
    assert_eq!(result, [0, 0, 0, 0, 0, 2, 1]);
    assert!(!machine.sub_irq());
    assert!(machine.sub_cpu().unwrap().halted());
    assert_eq!(machine.read_sub_memory(0x4020), 0);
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
fn text_dma_holds_the_bus_longer_with_memory_wait_and_once_per_skipped_pair() {
    // Two rows of 80 characters and 20 attribute pairs, then two bytes.
    for (skip_line, held_rows) in [(0, vec![0, 1, 2]), (0x80, vec![0, 2, 4])] {
        for (row, bytes) in held_rows.into_iter().zip([120, 120, 2]) {
            let profile = MachineProfile {
                main_cpu_clock: CpuClock::Mhz8,
                memory_wait: true,
                ..MachineProfile::default()
            };
            let roms = RomSet {
                n88: vec![0x76],
                n80: vec![0x76],
                ..RomSet::default()
            };
            let start = |dma: u8| {
                let mut machine =
                    Machine::new(profile, BasicMode::V1Soft, true, roms.clone(), EmptyMedia);
                for (port, value) in [
                    (0x51, 0),
                    (0x50, 78),
                    (0x50, 24),
                    (0x50, 15 | skip_line),
                    (0x50, 0x40),
                    (0x50, 0x13),
                    (0x64, 0),
                    (0x64, 0xf0),
                    (0x65, 241),
                    (0x65, 0x80),
                    (0x68, dma),
                    (0x51, 0x20),
                ] {
                    machine.write_main_port(port, value);
                }
                machine
            };
            let frame = {
                let mut machine = start(4);
                machine.run_frames(1, |_| {}).unwrap();
                machine.tick().value()
            };
            let edge = frame + (row * 20_591_u64).div_ceil(4);
            // The row starts while HALT is being fetched.
            let halted_at = |dma| {
                let mut machine = start(dma);
                machine
                    .advance_devices(GuestTick::new(edge - 1), |_| {})
                    .unwrap();
                machine.step_cpu(Cpu::Main, |_| {}).unwrap();
                machine.tick().value()
            };
            assert!(halted_at(0) < edge + 8);
            // Four T-states a byte, one for the clock and one for the WAIT.
            assert_eq!(halted_at(4), edge + bytes * 6, "{skip_line:02X} row {row}");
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

/// Runs `program` freely and one instruction at a time, which synchronizes
/// the devices at every port, and expects the same machine.
fn assert_matches_single_steps(
    program: &[u8],
    sub: &[u8],
    clock: CpuClock,
    basic: BasicMode,
    ports: &[(u16, u8)],
    checkpoints: &[u64],
) -> Machine {
    let start = || {
        let mut machine = with_basic(program, sub, clock, basic);
        for &(port, value) in ports {
            machine.write_main_port(port, value);
        }
        machine
    };
    let (mut fast, mut stepped) = (start(), start());
    let (mut actual, mut expected) = (Vec::new(), Vec::new());
    for &checkpoint in checkpoints {
        while stepped.tick().value() < checkpoint {
            stepped.step_cpu(Cpu::Main, |s| expected.push(s)).unwrap();
        }
        fast.run_until(stepped.tick(), |s| actual.push(s)).unwrap();
        assert_eq!(fast.main_cpu().registers, stepped.main_cpu().registers);
        assert_eq!(fast.main_cpu().t_states(), stepped.main_cpu().t_states());
        if let (Some(fast), Some(stepped)) = (fast.sub_cpu(), stepped.sub_cpu()) {
            assert_eq!(fast.registers, stepped.registers);
            assert_eq!(fast.t_states(), stepped.t_states());
        }
        for address in 0x9000..=0x90ff {
            assert_eq!(
                fast.peek_main_memory(address),
                stepped.peek_main_memory(address),
                "{clock:?} {basic:?} {address:04X} by {checkpoint}"
            );
        }
        assert_eq!(fast.text_dma_bytes(), stepped.text_dma_bytes());
        assert!(fast.latest_frame() == stepped.latest_frame());
        assert!(actual == expected);
    }
    fast
}

#[test]
fn repeated_register_steps_match_single_ticks_at_every_fetch() {
    // Carry survives INC and DEC. Cross the signed overflow and half-carry
    // boundaries, then let SCF and CCF sample the previous flag result.
    let code = [
        0x37, 0x2e, 0x7e, 0x2c, 0x2c, 0x2c, 0x2d, 0x2d, 0x3f, 0x3e, 0xfe, 0x3c, 0x3c, 0x3c, 0x37,
        0x3d, 0x3d, 0x3d, 0x76,
    ];
    for clock in [CpuClock::Mhz4, CpuClock::Mhz8] {
        let start = || {
            let mut machine = new(&[0xc3, 0x00, 0x90], &[], clock);
            for (offset, byte) in code.iter().enumerate() {
                machine.write_main_memory(0x9000 + offset as u16, *byte);
            }
            machine
        };
        let mut reference = start();
        for tick in 1..=210 {
            let at = GuestTick::new(tick);
            reference.run_until(at, |_| {}).unwrap();
            let mut fast = start();
            fast.run_until(at, |_| {}).unwrap();
            assert_eq!(
                fast.main_cpu().registers,
                reference.main_cpu().registers,
                "{clock:?} at {tick}"
            );
            assert_eq!(fast.main_cpu().t_states(), reference.main_cpu().t_states());
        }
        assert!(reference.main_cpu().halted());
    }
}

#[test]
fn stack_writes_match_single_ticks_even_between_bytes() {
    let program = assemble(&[
        (0, &[0x31, 0x10, 0x90, 0x01, 0x34, 0x12]), // LD SP,9010h / LD BC,1234h
        (6, &[0xc5, 0xcd, 0x20, 0x00, 0xff, 0x76]), // PUSH BC / CALL / RST 38h / HALT
        (0x20, &[0xdd, 0xe5, 0xdd, 0xe1, 0xc9]),    // PUSH IX / POP IX / RET
        (0x38, &[0xc9]),
    ]);
    for clock in [CpuClock::Mhz4, CpuClock::Mhz8] {
        let mut stepped = new(&program, &[], clock);
        for tick in 1..=240 {
            let at = GuestTick::new(tick);
            stepped.run_until(at, |_| {}).unwrap();
            let mut fast = new(&program, &[], clock);
            fast.run_until(at, |_| {}).unwrap();
            assert_eq!(fast.main_cpu().registers, stepped.main_cpu().registers);
            assert_eq!(fast.main_cpu().t_states(), stepped.main_cpu().t_states());
            for address in 0x900a..0x9010 {
                assert_eq!(
                    fast.peek_main_memory(address),
                    stepped.peek_main_memory(address),
                    "{clock:?} at {tick}, {address:04x}"
                );
            }
        }
        assert!(stepped.main_cpu().halted());
        assert_eq!(stepped.peek_main_memory(0x900e), 0x34);
        assert_eq!(stepped.peek_main_memory(0x900f), 0x12);
    }
}

#[test]
fn word_reads_at_ram_boundaries_match_single_steps() {
    // Run in plain RAM, then load across a mapping boundary or the end of memory.
    for address in [0x83ff_u16, 0x9020, 0xbfff, 0xefff, 0xffff] {
        let [lo, hi] = address.to_le_bytes();
        let program = assemble(&[
            (0, &[0x21, 0x20, 0x00, 0x11, 0x00, 0x91, 0x01, 0x09, 0x00]),
            (9, &[0xed, 0xb0, 0xc3, 0x00, 0x91]), // LDIR / JP 9100h
            (0x20, &[0x2a, lo, hi, 0x22, 0x00, 0x90, 0xc3, 0x00, 0x91]),
        ]);
        for clock in [CpuClock::Mhz4, CpuClock::Mhz8] {
            let ports = if address == 0xbfff {
                &[(0x5c, 0)][..]
            } else {
                &[]
            };
            let machine = assert_matches_single_steps(
                &program,
                &[],
                clock,
                BasicMode::V2,
                ports,
                &[647, 729, 1001, 1207, 9999],
            );
            for offset in 0..2 {
                assert_eq!(
                    machine.peek_main_memory(0x9000 + offset),
                    machine.peek_main_memory(address.wrapping_add(offset))
                );
            }
        }
    }
}

#[test]
fn port_40_loops_see_retrace_and_the_calendar_output_change_on_the_same_read() {
    // Log each new value of port 40h with R, which tells the reads apart.
    // Setting the clock first moves its edges off the 600 Hz ones, which
    // would otherwise synchronize the devices at the same tick.
    let program = [
        0x3e, 0x02, 0xd3, 0x10, 0xd3, 0x40, // time set: strobe command 2
        0xaf, 0xd3, 0x40, 0xd3, 0x10, 0x3e, 0x02, 0xd3, 0x40, // strobe command 0
        0xaf, 0xd3, 0x40, // which runs as the strobe falls
        0x21, 0x00, 0x90, // LD HL,9000h
        0xdb, 0x40, 0xb8, 0x28, 0xfb, // loop: IN A,(40h) / CP B / JR Z,loop
        0x47, 0x77, 0x23, // LD B,A / LD (HL),A / INC HL
        0xed, 0x5f, 0x77, 0x23, 0x18, 0xf2, // LD A,R / LD (HL),A / INC HL / JR loop
    ];
    for clock in [CpuClock::Mhz4, CpuClock::Mhz8] {
        for basic in [BasicMode::V2, BasicMode::V1Soft] {
            // The calendar's 1 Hz output rises after half a second.
            let half = pc88_machine::GUEST_HZ / 2;
            let checkpoints = [144_134, half - 1, half + 200_000];
            let machine =
                assert_matches_single_steps(&program, &[], clock, basic, &[], &checkpoints);
            let seen: Vec<u8> = (0x9000..machine.main_cpu().registers.hl)
                .step_by(2)
                .map(|at| machine.peek_main_memory(at))
                .collect();
            for bit in [0x20, 0x10] {
                assert!(seen.iter().any(|value| value & bit != 0), "{bit:02X}");
            }
        }
    }
}

#[test]
fn ssg_address_selection_and_reads_match_single_steps_around_timer_events() {
    let ports = [
        (0x44, 0x24),
        (0x45, 0xf0), // timer A period
        (0x44, 0x27),
        (0x45, 0x15), // start timer A
        (0x44, 0x07),
        (0x45, 0x3e), // SSG mixer
    ];
    let program = [
        0x3e, 0x07, 0xd3, 0x44, 0xdb, 0x45, 0x32, 0, 0x90, // mixer readback
        0x3e, 0x0e, 0xd3, 0x44, 0xdb, 0x45, 0x32, 1, 0x90, // input port
        0x3e, 0x08, 0xd3, 0x44, 0x3e, 0x0f, 0xd3, 0x45, // volume write
        0x3e, 0x27, 0xd3, 0x44, 0xdb, 0x44, 0x32, 2, 0x90, // BUSY and timer
        0xdb, 0x45, 0x32, 3, 0x90, 0xc3, 0, 0, // timer control readback
    ];
    for clock in [CpuClock::Mhz4, CpuClock::Mhz8] {
        let machine = assert_matches_single_steps(
            &program,
            &[0xdb, 0xfe, 0x18, 0xfc],
            clock,
            BasicMode::V2,
            &ports,
            &[97, 301, 791, 8192, 144_134, 201_000],
        );
        assert_eq!(machine.peek_main_memory(0x9000), 0x3e);
        assert_eq!(machine.peek_main_memory(0x9001), 0xff);
        assert_eq!(machine.peek_main_memory(0x9002) & 1, 1);
    }
}

#[test]
fn timer_loops_writing_text_during_its_dma_match_single_steps() {
    let program = [
        0x21, 0x00, 0xf0, 0x11, 0x00, 0x90, // LD HL,F000h / LD DE,9000h
        0x3e, 0x24, 0xd3, 0x44, 0x3e, 0xf0, 0xd3, 0x45, // timer A period
        0x3e, 0x27, 0xd3, 0x44, 0x3e, 0x15, 0xd3, 0x45, // start it
        0xdb, 0x44, 0x77, 0x2c, // loop: IN A,(44h) / LD (HL),A / INC L
        0xcb, 0x47, 0x28, 0xf8, // BIT 0,A / JR Z,loop
        0x3e, 0x27, 0xd3, 0x44, 0x3e, 0x15, 0xd3, 0x45, // clear its flag
        0xdb, 0x40, 0x12, 0x1c, 0x18, 0xea, // IN A,(40h) / LD (DE),A / INC E / JR loop
    ];
    let text_dma = [
        (0x64, 0),
        (0x64, 0xf0),
        (0x65, 0xff),
        (0x65, 0x87),
        (0x68, 4),
        // Start the display, so that V1S holds the bus from the first row on.
        (0x51, 0x20),
    ];
    for clock in [CpuClock::Mhz4, CpuClock::Mhz8] {
        for basic in [BasicMode::V2, BasicMode::V1Soft] {
            let machine = assert_matches_single_steps(
                &program,
                &[],
                clock,
                basic,
                &text_dma,
                &[9_999, 128_900, 131_071, 140_000, 300_000],
            );
            // The timer flag was seen, and so were both kinds of status.
            assert!(machine.main_cpu().registers.de > 0x9000);
            assert!(machine.text_dma_bytes().contains(&0));
        }
    }
}

#[test]
fn stack_writes_into_text_during_its_dma_match_single_steps() {
    // Fill A000h to A7FFh, which holds the text, with a new word each time.
    let program = [
        0x31, 0x00, 0xa8, // LD SP,A800h
        0xc5, 0xc5, 0xc5, 0xc5, 0x03, // loop: PUSH BC four times / INC BC
        0x21, 0x00, 0x60, 0x39, // LD HL,6000h / ADD HL,SP
        0x38, 0xf5, // JR C,loop
        0x18, 0xf0, // JR 0
    ];
    let text_dma = [
        (0x64, 0),
        (0x64, 0xa0),
        (0x65, 0xff),
        (0x65, 0x87),
        (0x68, 4),
        (0x51, 0x20),
    ];
    for clock in [CpuClock::Mhz4, CpuClock::Mhz8] {
        for basic in [BasicMode::V2, BasicMode::V1Hard] {
            let machine = assert_matches_single_steps(
                &program,
                &[],
                clock,
                basic,
                &text_dma,
                &[150_001, 181_003, 210_007, 300_001, 340_009],
            );
            assert!(machine.main_cpu().registers.bc > 0x100);
            assert!(machine.text_dma_bytes().iter().any(|&byte| byte > 1));
        }
    }
}

#[test]
fn a_retrace_interrupt_after_a_switch_to_more_rows_matches_single_steps() {
    // In the retrace of 23 rows, 25 rows put the beam back among the active
    // lines. The next retrace is a few lines away, while the flag of the
    // earlier one stays set until the next line.
    let geometry = |rows: u8| {
        let mut code = vec![0x3e, 0x00, 0xd3, 0x51];
        for parameter in [0xce, 0x80 | (rows - 1), 0x07, 0xb8, 0x13] {
            code.extend([0x3e, parameter, 0xd3, 0x50]);
        }
        code.extend([0x3e, 0x20, 0xd3, 0x51]);
        code
    };
    let mut body = geometry(23);
    body.extend([0xdb, 0x40, 0xe6, 0x20, 0x20, 0xfa]); // IN A,(40h) / AND 20h / JR NZ
    body.extend([0xdb, 0x40, 0xe6, 0x20, 0x28, 0xfa]); // the same with JR Z
    // LD A,E / ADD A,37 / LD E,A / LD B,A / DJNZ: up to 12 lines
    body.extend([0x7b, 0xc6, 0x25, 0x5f, 0x47, 0x10, 0xfe]);
    body.extend(geometry(25));
    // LD BC,400 / wait: DEC BC / LD A,B / OR C / JR NZ,wait
    body.extend([0x01, 0x90, 0x01, 0x0b, 0x78, 0xb1, 0x20, 0xfb]);
    body.extend([0xc3, 0x40, 0x00]); // JP 40h
    let program = assemble(&[
        // LD SP,BE00h / IM 1 / LD IX,9000h / EI / JR 40h
        (
            0x00,
            &[
                0x31, 0x00, 0xbe, 0xed, 0x56, 0xdd, 0x21, 0x00, 0x90, 0xfb, 0x18, 0x34,
            ],
        ),
        (0x38, &[0xc3, 0xc0, 0x00]),
        (0x40, &body),
        // Log how far the wait got: PUSH AF / LD (IX+0),C / INC IX
        // LD A,7 / OUT (E4h),A / POP AF / EI / RET
        (
            0xc0,
            &[
                0xf5, 0xdd, 0x71, 0x00, 0xdd, 0x23, 0x3e, 0x07, 0xd3, 0xe4, 0xf1, 0xfb, 0xc9,
            ],
        ),
    ]);
    for clock in [CpuClock::Mhz4, CpuClock::Mhz8] {
        for basic in [BasicMode::V2, BasicMode::V1Hard] {
            let machine = assert_matches_single_steps(
                &program,
                &[],
                clock,
                basic,
                &[(0xe4, 7), (0xe6, 2)],
                &[400_009, 800_011, 1_500_007, 3_000_017],
            );
            assert!((0x9014..0x9100).contains(&machine.main_cpu().registers.ix));
        }
    }
}

/// Keeps a disk change pending, and records each step that could apply it.
#[derive(Default)]
struct IdleLog {
    calls: Vec<(u8, u64)>,
}

impl Media for IdleLog {
    fn ready(&self, _: u8) -> bool {
        false
    }
    fn write_protected(&self, _: u8) -> bool {
        false
    }
    fn sector_count(&self, _: Track) -> usize {
        0
    }
    fn sector(&self, _: Track, _: usize) -> Option<Sector<'_>> {
        None
    }
    fn write_sector(&mut self, _: Track, _: usize, _: &[u8], _: bool) -> Result<(), MediaError> {
        Err(MediaError::MissingSector)
    }
    fn format_track(&mut self, _: Track, _: &[SectorId], _: u8) -> Result<(), MediaError> {
        Err(MediaError::MissingSector)
    }
    fn needs_idle_notification(&self) -> bool {
        true
    }
    fn drive_idle(&mut self, unit: u8, now: u64) {
        self.calls.push((unit, now));
    }
}

#[test]
fn a_pending_disk_change_sees_the_same_steps_as_without_run_ahead() {
    let programs: [&[u8]; 5] = [
        // Timer A changes its flag every 64 periods, and the loop resets it.
        &[
            0x3e, 0x24, 0xd3, 0x44, 0x3e, 0xf0, 0xd3, 0x45, 0x3e, 0x27, 0xd3, 0x44, 0x3e, 0x15,
            0xd3, 0x45, 0x06, 0x80, 0x10, 0xfe, 0x18, 0xf6,
        ],
        &[0x23, 0x7c, 0xb5, 0x18, 0xfb], // a loop without ports
        &[0xdb, 3, 0xcb, 0x57, 0x20, 0xfa, 0x76], // a keyboard poll, which is skipped
        &[
            0x31, 0x00, 0x91, 0xcd, 0x10, 0x00, 0x18, 0xfb, 0, 0, 0, 0, 0, 0, 0, 0, //
            0xdb, 0x40, 0xe6, 0x40, 0xdb, 0x03, 0xc9, // two ports in a subroutine
        ],
        // Writes that change nothing, which text DMA does not hold up.
        &[0xaf, 0x32, 0x00, 0x90, 0x32, 0x00, 0x90, 0x18, 0xf8],
    ];
    for clock in [CpuClock::Mhz4, CpuClock::Mhz8] {
        for program in programs {
            // One unit moves the command by a NOP.
            for delay in 0..12_u8 {
                // Drive 0's notifications stop while its command runs.
                let stamps = |run_ahead: bool| {
                    let roms = RomSet {
                        n88: program.to_vec(),
                        disk_rom: [
                            &[0; 3][..usize::from(delay % 4)],
                            // The first byte makes the drive busy, so wait before it.
                            &[0x06, 1 + delay / 4, 0x10, 0xfe, 0x3e, 0x0f, 0xd3, 0xfb],
                            &[0xaf, 0xd3, 0xfb, 0x3c, 0xd3, 0xfb], // start the seek
                            &[0x06, 0x03, 0x10, 0xfe, 0xdb, 0xfa, 0x18, 0xf8], // poll on
                        ]
                        .concat(),
                        ..RomSet::default()
                    };
                    let profile = MachineProfile {
                        main_cpu_clock: clock,
                        ..MachineProfile::default()
                    };
                    let mut machine =
                        Machine::new(profile, BasicMode::V2, true, roms, IdleLog::default());
                    // Text DMA runs in the retrace.
                    for (port, value) in
                        [(0x64, 0), (0x64, 0xf0), (0x65, 29), (0x65, 0x80), (0x68, 4)]
                    {
                        machine.write_main_port(port, value);
                    }
                    // A watch keeps the CPUs from running ahead.
                    let watches = [WriteWatch {
                        space: WatchSpace::Region(MemoryRegion::GvramRed),
                        start: 0,
                        length: 1,
                    }];
                    let watches = if run_ahead { &[][..] } else { &watches };
                    let hit = machine.run_frames_watched(1, watches, |_| {}).unwrap();
                    assert!(hit.is_none());
                    let mut calls = machine.media().calls.clone();
                    calls.dedup();
                    calls
                };
                let expected = stamps(false);
                assert!(expected.len() > 200);
                assert!(stamps(true) == expected, "{clock:?} {program:02X?} {delay}");
            }
        }
    }
}

/// While it polls the PIO, the sub CPU runs ahead to the end of the frame, or
/// to the next FDC event. The main CPU can end the frame earlier.
#[test]
fn a_polling_sub_cpu_stops_with_shortened_frames_and_wakes_at_fdc_interrupts() {
    // IN A,(FEh) / AND 1 / ADD A,B / LD B,A / JR
    const POLL: &[u8] = &[
        0x3e, 0x92, 0xd3, 0xff, 0xdb, 0xfe, 0xe6, 0x01, 0x80, 0x47, 0x18, 0xf8,
    ];
    // Seek a track / IN A,(FEh) / EI / HALT / INC D / sense the interrupt / JR,
    // with a DJNZ after each access to the FDC
    const SEEK: &[u8] = &[
        0x3e, 0x92, 0xd3, 0xff, 0x3e, 0x0f, 0xd3, 0xfb, 0x06, 0x20, 0x10, 0xfe, 0x3e, 0x00, 0xd3,
        0xfb, 0x06, 0x20, 0x10, 0xfe, 0x3e, 0x01, 0xd3, 0xfb, 0x06, 0x20, 0x10, 0xfe, 0xdb, 0xfe,
        0xfb, 0x76, 0x14, 0x3e, 0x08, 0xd3, 0xfb, 0x06, 0x20, 0x10, 0xfe, 0xdb, 0xfb, 0x06, 0x20,
        0x10, 0xfe, 0xdb, 0xfb, 0x06, 0x20, 0x10, 0xfe, 0x18, 0xcd,
    ];
    for clock in [CpuClock::Mhz4, CpuClock::Mhz8] {
        for (sub, delay) in [POLL, SEEK]
            .into_iter()
            .flat_map(|sub| [0x08, 0x14].map(|delay| (sub, delay)))
        {
            let mut program = vec![0x3e, 0x9b, 0xd3, 0xff];
            for geometry in [
                [0xce, 0x98, 0x6f, 0x58, 0x13],
                [0xce, 0x80, 0x60, 0x18, 0x13],
            ] {
                // LD BC / DEC BC / LD A,B / OR C / JR NZ
                program.extend([0x01, 0x34, delay, 0x0b, 0x78, 0xb1, 0x20, 0xfb]);
                program.extend([0xaf, 0xd3, 0x51]);
                for value in geometry {
                    program.extend([0x3e, value, 0xd3, 0x50]);
                }
            }
            program.extend([0xc3, 0x04, 0x00]);
            let frames = |run_ahead: bool| {
                let mut machine = new(&program, sub, clock);
                // A watch keeps the CPUs from running ahead.
                let watch = WriteWatch {
                    space: WatchSpace::Region(MemoryRegion::GvramRed),
                    start: 0,
                    length: 1,
                };
                let watches = if run_ahead { &[][..] } else { &[watch] };
                let mut frames = Vec::new();
                while machine.tick().value() < 1_500_000 {
                    let hit = machine.run_frames_watched(1, watches, |_| {}).unwrap();
                    assert!(hit.is_none());
                    let sub = machine.sub_cpu().unwrap();
                    frames.push((machine.tick(), sub.registers, sub.t_states()));
                }
                frames
            };
            let expected = frames(false);
            let mut lengths = expected
                .windows(2)
                .map(|frames| frames[1].0.value() - frames[0].0.value());
            assert!(lengths.any(|ticks| ticks < 100_000), "{clock:?} {delay}");
            let woken = expected.iter().any(|frame| frame.1.de >> 8 != 0);
            assert_eq!(woken, sub == SEEK, "{clock:?} {delay}");
            assert!(frames(true) == expected, "{clock:?} {delay} {sub:02X?}");
        }
    }
}

/// One track of 16 sectors of 256 bytes.
#[derive(Debug)]
struct OneTrack([u8; 256]);

impl Media for OneTrack {
    fn ready(&self, unit: u8) -> bool {
        unit == 0
    }
    fn write_protected(&self, _: u8) -> bool {
        false
    }
    fn sector_count(&self, _: Track) -> usize {
        16
    }
    fn sector(&self, track: Track, slot: usize) -> Option<Sector<'_>> {
        Some(Sector {
            id: [track.cylinder, track.head, slot as u8 + 1, 1].into(),
            bytes: &self.0,
            deleted: false,
            status: 0,
        })
    }
    fn write_sector(&mut self, _: Track, _: usize, _: &[u8], _: bool) -> Result<(), MediaError> {
        Err(MediaError::WriteProtected)
    }
    fn format_track(&mut self, _: Track, _: &[SectorId], _: u8) -> Result<(), MediaError> {
        Err(MediaError::WriteProtected)
    }
    fn needs_idle_notification(&self) -> bool {
        false
    }
}

/// How far both CPUs are after each frame, and at the end the PIO's record of
/// status reads, which state files hold.
#[derive(Debug, PartialEq)]
struct Progress {
    frames: Vec<[(Registers, u64); 2]>,
    drive_active: bool,
    poll_boundaries: Vec<bool>,
}

impl Progress {
    /// Runs a machine whose CPUs run ahead, or step together.
    fn of(machine: &mut Machine<OneTrack>, frames: usize, run_ahead: bool) -> Self {
        // A watch keeps the CPUs from running ahead.
        let watch = WriteWatch {
            space: WatchSpace::Region(MemoryRegion::GvramRed),
            start: 0,
            length: 1,
        };
        let watches = if run_ahead { &[][..] } else { &[watch] };
        let frames = (0..frames)
            .map(|_| {
                let hit = machine.run_frames_watched(1, watches, |_| {}).unwrap();
                assert!(hit.is_none());
                [machine.main_cpu(), machine.sub_cpu().unwrap()]
                    .map(|cpu| (cpu.registers, cpu.t_states()))
            })
            .collect();
        let state = format!("{machine:?}");
        Self {
            frames,
            drive_active: machine.drive_activity(0),
            poll_boundaries: state
                .match_indices("next_poll_boundary: ")
                .map(|(at, name)| state[at + name.len()..].starts_with("true"))
                .collect(),
        }
    }
}

/// PIO inputs, then READ DATA of sectors 1 to 16 of drive `unit`, whose bytes
/// are at 0040h, and `rest`.
fn reading(unit: u8, rest: &[u8]) -> Vec<u8> {
    let mut code = vec![
        0x3e, 0x9b, 0xd3, 0xff, 0x21, 0x40, 0x00, 0x01, 0xfb, 0x09, //
        0xdb, 0xfa, 0x07, 0x30, 0xfb, 0xed, 0xa3, 0x20, 0xf7,
    ];
    code.extend(rest);
    code.resize(0x40, 0);
    code.extend([0x46, unit, 0, 0, 1, 1, 16, 0x0e, 0xff]);
    code
}

/// While it polls the PIO, the sub CPU runs ahead to the FDC's next event, but
/// not past an acknowledge, which could not be taken back.
#[test]
fn a_polling_sub_cpu_meets_fdc_events_and_interrupts_on_the_same_cycle() {
    // Main: change port C every 5 ms or so, or only halt.
    let writes = |delay: u8| {
        vec![
            0x3e, 0x9b, 0xd3, 0xff, 0x01, delay, 0x07, 0x0b, 0x78, 0xb1, 0x20, 0xfb, //
            0x14, 0x7a, 0xd3, 0xfe, 0x18, 0xf2,
        ]
    };
    let halt = vec![0x3e, 0x9b, 0xd3, 0xff, 0x76];
    let mut programs = Vec::new();
    // Count passes of IN A,(FEh) / IN A,(FAh) until a byte is ready. Each comes
    // a fixed time after the last read, so the padding, NOPs and LD C,n, picks
    // the cycle it meets. 69 T-states end the status read at the same time.
    for (nops, loads) in [(0, 0), (1, 0), (3, 0), (15, 1), (17, 0), (12, 3), (14, 2)] {
        let mut wait = vec![0x13, 0xdb, 0xfe];
        wait.extend([0x0e, 0x00].repeat(loads));
        wait.resize(3 + 2 * loads + nops, 0);
        let pad = (2 * loads + nops) as u8;
        wait.extend([0xdb, 0xfa, 0x07, 0x30, 0xf8 - pad]);
        wait.extend([0xdb, 0xfb, 0x80, 0x47, 0x18, 0xf2 - pad]);
        programs.push((halt.clone(), reading(0, &wait)));
    }
    for delay in 0..8 {
        // An unready drive ends the command at once. Poll the PIO, EI / HALT,
        // read the result and start again.
        let result = [
            0x06, 0x30, 0x10, 0xfe, 0xdb, 0xfe, 0xdb, 0xfe, 0xdb, 0xfe, 0xdb, 0xfe, 0xdb, 0xfe,
            0xfb, 0x76, 0x14, //
            0xdb, 0xfa, 0xe6, 0x10, 0xca, 0x04, 0x00, 0xdb, 0xfb, 0x18, 0xf5,
        ];
        programs.push((writes(delay * 31), reading(1, &result)));
    }
    // One interrupt ends only one HALT.
    programs.push((
        halt,
        reading(0, &[0xfb, 0x76, 0xfb, 0x76, 0x14, 0x18, 0xfd]),
    ));
    for clock in [CpuClock::Mhz4, CpuClock::Mhz8] {
        for (main, sub) in &programs {
            let progress = |run_ahead: bool| {
                let roms = RomSet {
                    n88: main.clone(),
                    disk_rom: sub.clone(),
                    ..RomSet::default()
                };
                let profile = MachineProfile {
                    main_cpu_clock: clock,
                    ..MachineProfile::default()
                };
                let mut machine =
                    Machine::new(profile, BasicMode::V2, true, roms, OneTrack([0x5a; 256]));
                Progress::of(&mut machine, 6, run_ahead)
            };
            assert!(progress(true) == progress(false), "{clock:?} {sub:02x?}");
        }
    }
}

/// The CPUs run ahead of each other between their PIO accesses, and the FDC
/// with the sub CPU.
#[test]
fn loading_from_a_disk_matches_single_steps() {
    // Ask for a byte with bit 5 of port C, wait for bit 0, and store it.
    const RECEIVE: &[u8] = &[
        0x7a, 0xee, 0x20, 0x57, 0xd3, 0xfe, 0xdb, 0xfe, 0xe6, 0x01, 0xbb, 0x28, 0xf9, 0x5f, 0xdb,
        0xfc, 0x77, 0x2c,
    ];
    // Send READ DATA from 0040h.
    const COMMAND: &[u8] = &[
        0x3e, 0x91, 0xd3, 0xff, 0x11, 0x02, 0x00, 0x21, 0x40, 0x00, 0x01, 0xfb, 0x09, 0xdb, 0xfa,
        0x07, 0x30, 0xfb, 0xed, 0xa3, 0x20, 0xf7,
    ];
    // EI / HALT, or a poll of the FDC status, before each byte or the result.
    const WAITS: [&[u8]; 2] = [&[0xfb, 0x76], &[0xdb, 0xfa, 0x07, 0x30, 0xfb]];
    // Hand on a byte when bit 1 changes. Read the result to its end.
    const SEND: &[u8] = &[
        0xdb, 0xfa, 0xe6, 0x20, 0x28, 0x17, 0xdb, 0xfb, 0xd3, 0xfd, 0xdb, 0xfe, 0xab, 0xe6, 0x02,
        0x20, 0xf9, 0x7b, 0xee, 0x02, 0x5f, 0x7a, 0xee, 0x10, 0x57, 0xd3, 0xfe,
    ];
    const RESULT: &[u8] = &[0xdb, 0xfa, 0xe6, 0x10, 0x28, 0x04, 0xdb, 0xfb, 0x18, 0xf6];
    for clock in [CpuClock::Mhz4, CpuClock::Mhz8] {
        for (wait, delay, high) in [(0, 1, false), (0, 40, true), (1, 2, true), (1, 3, false)] {
            let mut sub = [COMMAND, WAITS[wait], SEND].concat();
            let back = (COMMAND.len() as i32 - sub.len() as i32 - 2) as u8;
            sub.extend([0x18, back]);
            sub.extend(RESULT);
            sub.extend([0xc3, 0x07, 0x00]);
            sub.resize(0x40, 0);
            sub.extend([0x46, 0, 0, 0, 1, 1, 2, 0x0e, 0xff]);
            // DI / LD DE,0 / LD HL,9000h, or the same at E400h.
            let page = if high { 0xe4 } else { 0 };
            let mut main = vec![0xf3, 0x3e, 0x91, 0xd3, 0xff, 0x11, 0, 0, 0x21, 0, 0x90];
            main.extend([0xc3, 0x20, page]);
            main.resize(0x20, 0);
            main.extend(RECEIVE);
            main.extend([0x06, delay, 0x10, 0xfe, 0xc3, 0x20, page]);
            let run = |run_ahead: bool| {
                let roms = RomSet {
                    n88: main.clone(),
                    disk_rom: sub.clone(),
                    ..RomSet::default()
                };
                let profile = MachineProfile {
                    main_cpu_clock: clock,
                    ..MachineProfile::default()
                };
                let media = OneTrack(std::array::from_fn(|i| i as u8 ^ 0xa5));
                let mut machine = Machine::new(profile, BasicMode::V2, true, roms, media);
                for (i, &byte) in main.iter().enumerate() {
                    machine.write_main_memory(0xe400 + i as u16, byte);
                }
                let progress = Progress::of(&mut machine, 8, run_ahead);
                let loaded = (0..256)
                    .map(|i| machine.peek_main_memory(0x9000 + i))
                    .collect::<Vec<_>>();
                (progress, loaded)
            };
            let expected = run(false);
            let loaded = expected.1.iter().zip(0..=255_u8);
            assert!(loaded.into_iter().all(|(&byte, i)| byte == i ^ 0xa5));
            assert!(run(true) == expected, "{clock:?} {wait} {delay} {high}");
        }
    }
}

#[test]
fn palette_changes_after_several_lines_match_short_runs() {
    // Select the analog palette, then change color zero after each DJNZ loop.
    let program = [
        0x3e, 0x20, 0xd3, 0x32, 0x06, 0x60, 0x10, 0xfe, 0x3c, 0xe6, 0x3f, 0xd3, 0x54, 0x18, 0xf5,
    ];
    for clock in [CpuClock::Mhz4, CpuClock::Mhz8] {
        let mut whole = new(&program, &[0x76], clock);
        let mut short = new(&program, &[0x76], clock);
        let mut pcm = Vec::new();
        let mut expected = Vec::new();
        whole.run_frames(1, |sample| pcm.push(sample)).unwrap();
        while short.tick() < whole.tick() {
            let end = short.tick().checked_advance(64).unwrap().min(whole.tick());
            short
                .run_until(end, |sample| expected.push(sample))
                .unwrap();
        }
        let frame = whole.latest_frame().unwrap();
        assert!(frame.pixels.iter().any(|&pixel| pixel != frame.pixels[0]));
        assert_eq!(frame, short.latest_frame().unwrap());
        assert_eq!(pcm, expected);
        assert_eq!(whole.main_cpu().registers, short.main_cpu().registers);
    }
}

/// Mix private ports with display changes and writes inside and outside
/// the text DMA block.
#[test]
fn private_ports_and_writes_beside_text_dma_match_single_steps() {
    const STEPS: [&[u8]; 29] = [
        &[0xd3, 0x5c],             // select a graphics plane
        &[0xd3, 0x5e],             //
        &[0xd3, 0x5f],             // or main RAM
        &[0xd3, 0x54],             // palette
        &[0xd3, 0x57],             //
        &[0xd3, 0x52],             // background
        &[0xd3, 0x53],             // layers
        &[0xd3, 0x34],             // ALU
        &[0xd3, 0x35],             //
        &[0x3e, 0x40, 0xd3, 0x32], // ALU access
        &[0x3e, 0x80, 0xd3, 0x32], // sound IRQ masked
        &[0x3e, 0x20, 0xd3, 0x32], // sound IRQ on, analog palette
        &[0x3e, 0x10, 0xd3, 0x32], // text RAM hidden
        &[0x3e, 0x08, 0xd3, 0x31], // graphics on
        &[0x3e, 0x18, 0xd3, 0x31], // in color
        &[0xd3, 0x70],             // text window
        &[0xd3, 0x78],             //
        &[0x32, 0x20, 0x80],       //
        &[0x3a, 0x20, 0x80],       //
        &[0xd3, 0xe8],             // kanji ROM
        &[0xdb, 0xe9],             //
        &[0xd3, 0x44],             // sound chip
        &[0x32, 0x40, 0xc1],       // graphics or main RAM
        &[0x3a, 0x40, 0xc1],       //
        &[0x32, 0x80, 0xf0],       // in the DMA block
        &[0x32, 0x00, 0xf8],       // after it
        &[0x32, 0x00, 0x90],       // main RAM, which text DMA can read as well
        &[0x32, 0x80, 0x90],       //
        &[0xed, 0x5f],             // LD A,R
    ];
    // Text DMA of 250 bytes, display, timer A.
    let ports = |text| {
        [
            (0x64, 0),
            (0x64, text),
            (0x65, 0xf9),
            (0x65, 0x80),
            (0x68, 4),
            (0x51, 0x20),
            (0x31, 0x18),
            (0xe4, 7),
            (0x44, 0x24),
            (0x45, 0xf0),
            (0x44, 0x27),
            (0x45, 0x15),
        ]
    };
    let mut random = 0x88_u32;
    for (clock, basic) in [
        (CpuClock::Mhz4, BasicMode::V2),
        (CpuClock::Mhz8, BasicMode::V2),
        (CpuClock::Mhz8, BasicMode::V1Soft),
    ] {
        for round in 0..16 {
            let text = [0xf0, 0x90][round % 2];
            // Interrupts: count in B.
            let mut program = assemble(&[
                (0x00, &[0x31, 0xe0, 0x90, 0xed, 0x56, 0xfb, 0x18, 0x40]),
                (
                    0x38,
                    &[0xf5, 0x04, 0x3e, 0x07, 0xd3, 0xe4, 0xf1, 0xfb, 0xc9],
                ),
                (0x48, &[]),
            ]);
            for _ in 0..40 {
                random = random.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                program.extend_from_slice(STEPS[(random >> 16) as usize % STEPS.len()]);
            }
            program.extend([0xc3, 0x48, 0x00]);
            assert_matches_single_steps(
                &program,
                &[],
                clock,
                basic,
                &ports(text),
                &[144_134, 200_000, 432_500],
            );
        }
    }
}

/// Lays code out at fixed addresses, as the interrupt handler needs.
fn assemble(parts: &[(usize, &[u8])]) -> Vec<u8> {
    let mut code = Vec::new();
    for &(at, bytes) in parts {
        assert!(code.len() <= at);
        code.resize(at, 0);
        code.extend_from_slice(bytes);
    }
    code
}

/// Waiting loops are skipped when they repeat exactly. Each of these either
/// ends at an event or only looks like such a loop.
#[test]
fn waiting_loops_match_single_steps() {
    // INC (90F0h), accept the next interrupt and return.
    const HANDLER: &[u8] = &[
        0xf5, 0xe5, 0x21, 0xf0, 0x90, 0x34, 0x3e, 0x07, 0xd3, 0xe4, 0xe1, 0xf1, 0xfb, 0xc9,
    ];
    // Append R to the log at DE, then clear A.
    const LOG: &[u8] = &[0xed, 0x5f, 0x12, 0x1c, 0xcb, 0xbb, 0xaf, 0xc9];
    // Each program, and a byte it changes if it ran as intended.
    let programs = [
        // LUMINAS: wait for the handler to change a byte.
        (
            "memory",
            Some(0x9000),
            assemble(&[
                (
                    0x00,
                    &[0x31, 0xe0, 0x90, 0x11, 0x00, 0x90, 0x21, 0xf0, 0x90],
                ),
                (0x09, &[0xed, 0x56, 0xfb, 0x7e, 0xbe, 0x28, 0xfd]),
                (0x10, &[0xcd, 0x60, 0x00, 0x18, 0xf7]),
                (0x38, HANDLER),
                (0x60, LOG),
            ]),
        ),
        // 88 WARS: poll the timer and the retrace in a subroutine.
        (
            "two ports",
            Some(0x9000),
            assemble(&[
                (0x00, &[0x31, 0xe0, 0x90, 0x11, 0x00, 0x90]),
                (
                    0x06,
                    &[0xcd, 0x20, 0x00, 0x28, 0xfb, 0xcd, 0x60, 0x00, 0x18, 0xf6],
                ),
                (0x20, &[0xdb, 0x44, 0x6f, 0xe6, 0x01, 0xc0]),
                (0x26, &[0xdb, 0x40, 0xcb, 0x6f, 0xc9]),
                (0x60, LOG),
            ]),
        ),
        // Two subroutines overwrite each other's return address.
        (
            "changing stack",
            None,
            assemble(&[
                (
                    0x00,
                    &[0x31, 0xe0, 0x90, 0xcd, 0x20, 0x00, 0xcd, 0x22, 0x00],
                ),
                (0x09, &[0x18, 0xf8]),
                (0x20, &[0xdb, 0x40, 0xc9]),
            ]),
        ),
        // Only the refresh counter differs between the passes, and ends them.
        (
            "refresh",
            Some(0x9000),
            assemble(&[
                (0x00, &[0x31, 0xe0, 0x90, 0x11, 0x00, 0x90]),
                (
                    0x06,
                    &[0xed, 0x5f, 0xfe, 0x34, 0x28, 0x03, 0xaf, 0x18, 0xf7],
                ),
                (0x0f, &[0xcd, 0x60, 0x00, 0x18, 0xf2]),
                (0x60, LOG),
            ]),
        ),
        // Fetch both bytes of LD A,R from plain RAM. The loop returns to
        // the same registers but must still increment (HL) when R matches.
        (
            "refresh in RAM",
            Some(0x9000),
            assemble(&[
                // Copy ten bytes to 9100h and jump there with HL = 9000h.
                (
                    0x00,
                    &[0x21, 0x20, 0x00, 0x11, 0x00, 0x91, 0x01, 0x0a, 0x00],
                ),
                (0x09, &[0xed, 0xb0, 0x21, 0x00, 0x90, 0xc3, 0x00, 0x91]),
                (
                    0x20,
                    &[0xed, 0x5f, 0xe6, 0x3e, 0x20, 0x01, 0x34, 0xaf, 0x18, 0xf6],
                ),
            ]),
        ),
        // Interrupts are accepted only in the middle of the loop.
        (
            "EI in the loop",
            Some(0x90f0),
            assemble(&[
                (0x00, &[0x31, 0xe0, 0x90, 0xed, 0x56]),
                (0x05, &[0xaf, 0xfb, 0xaf, 0xf3]),
                (0x09, &[0xaf, 0xaf, 0xaf, 0xaf, 0xaf, 0xaf, 0x18, 0xf4]),
                (0x38, HANDLER),
            ]),
        ),
        // Only memory counts the passes.
        (
            "memory counter",
            None,
            assemble(&[(0x00, &[0x21, 0x00, 0x90, 0x34, 0x7e, 0xaf, 0x18, 0xfb])]),
        ),
        // The graphics WAIT differs between the display and the retrace.
        (
            "graphics read",
            None,
            assemble(&[(0x00, &[0xd3, 0x5c, 0x3a, 0x00, 0xc0, 0xaf, 0x18, 0xfa])]),
        ),
        // The text that its own DMA fetches, rewritten and then changed.
        (
            "text write",
            None,
            assemble(&[
                (0x00, &[0x21, 0x00, 0xf0, 0x11, 0x00, 0x90]),
                (
                    0x06,
                    &[
                        0x77, 0xdb, 0x40, 0xe6, 0x20, 0x28, 0xf9, 0x2c, 0x3c, 0x77, 0x18, 0xf4,
                    ],
                ),
            ]),
        ),
        // The peer changes the PIO between deadlines.
        (
            "PIO",
            None,
            assemble(&[
                (
                    0x00,
                    &[0x31, 0xe0, 0x90, 0x11, 0x00, 0x90, 0x3e, 0x9b, 0xd3, 0xff],
                ),
                (
                    0x0a,
                    &[
                        0xcd, 0x20, 0x00, 0xb8, 0x28, 0xfa, 0x47, 0xcd, 0x60, 0x00, 0x18, 0xf4,
                    ],
                ),
                (0x20, &[0xdb, 0xfe, 0xc9]),
                (0x60, LOG),
            ]),
        ),
    ];
    let ports = [
        (0x64, 0),
        (0x64, 0xf0),
        (0x65, 0xff),
        (0x65, 0x87),
        (0x68, 4),
        (0x51, 0x20),
        (0x31, 0x08), // graphics on, so its WAIT follows the retrace
        (0xe4, 7),
        (0xe6, 3), // VRTC and the 600 Hz clock
        (0x44, 0x24),
        (0x45, 0xf0),
        (0x44, 0x27),
        (0x45, 0x15),
    ];
    // Without a sub CPU, with one that polls the PIO as DISK.ROM does, and with
    // one that signals through it at uneven intervals.
    let subs: [&[u8]; 3] = [
        &[],
        &[0xdb, 0xfe, 0x0f, 0x18, 0xfb],
        &[
            0x3e, 0x92, 0xd3, 0xff, 0x0c, 0x41, 0x10, 0xfe, 0x79, 0x07, 0x07, 0x07, 0x07, 0xd3,
            0xfe, 0x18, 0xf3,
        ],
    ];
    for (name, changes, program) in &programs {
        for sub in subs {
            for (clock, basic) in [
                (CpuClock::Mhz4, BasicMode::V2),
                (CpuClock::Mhz8, BasicMode::V2),
                (CpuClock::Mhz8, BasicMode::V1Soft),
            ] {
                println!("{name} {clock:?} {basic:?}, sub {sub:02X?}");
                let machine = assert_matches_single_steps(
                    program,
                    sub,
                    clock,
                    basic,
                    &ports,
                    &[9_999, 128_900, 131_071, 150_000, 180_000],
                );
                if let Some(address) = *changes {
                    let initial = with_basic(program, sub, clock, basic);
                    assert_ne!(
                        machine.peek_main_memory(address),
                        initial.peek_main_memory(address)
                    );
                }
            }
        }
    }
}

#[test]
fn a_waiting_loop_is_timed_again_when_the_display_changes_its_waits() {
    // In V1S, selecting a graphics plane slows every fetch during the display.
    for clock in [CpuClock::Mhz4, CpuClock::Mhz8] {
        for offset in 0..64 {
            let start = || {
                let program = [0xdb, 0x03, 0xaf, 0x18, 0xfb]; // IN A,(3) / XOR A / JR
                let mut machine = with_basic(&program, &[], clock, BasicMode::V1Soft);
                machine.write_main_port(0x31, 8);
                machine.write_main_port(0x5c, 0);
                machine
                    .advance_devices(GuestTick::new(142_000 + offset), |_| {})
                    .unwrap();
                machine
            };
            let (mut fast, mut stepped) = (start(), start());
            // The retrace ends at 144,134.
            while stepped.tick().value() < 146_000 {
                stepped.step_cpu(Cpu::Main, |_| {}).unwrap();
            }
            fast.run_until(stepped.tick(), |_| {}).unwrap();
            assert_eq!(fast.main_cpu().registers, stepped.main_cpu().registers);
            assert_eq!(fast.main_cpu().t_states(), stepped.main_cpu().t_states());
        }
    }
}

/// A transfer in which each CPU waits for the other's signal, twice a byte.
struct Transfer(u32);

impl Transfer {
    /// Where the main CPU runs its part: ROM, RAM, and above C000h, where the
    /// WAIT can depend on the display.
    const PLACES: [u16; 4] = [0x0100, 0x9100, 0xc100, 0xf100];
    /// The interrupt handler reads the PIO's data port and writes to it.
    const HANDLER: &[u8] = &[
        0xf5, 0xe5, 0xdb, 0xfc, 0x21, 0xf0, 0x90, 0x86, 0x77, 0xd3, 0xfd, 0x3e, 0x07, 0xd3, 0xe4,
        0xe1, 0xf1, 0xfb, 0xc9,
    ];

    fn below(&mut self, limit: usize) -> usize {
        self.0 = self.0.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (self.0 >> 16) as usize % limit
    }

    /// Polls the peer's signal until it is `set`.
    fn wait(&mut self, code: &mut Vec<u8>, base: u16, set: bool) {
        let start = code.len();
        code.extend([0xdb, 0xfe]);
        // Those that test the carry use the other two jumps.
        let (test, carry): (&[u8], _) = [
            (&[0xcb, 0x47][..], false),  // BIT 0,A
            (&[0xe6, 0x01], false),      // AND 1
            (&[0x0f], true),             // RRCA
            (&[0x1f], true),             // RRA
            (&[0x4f, 0xb7, 0x1f], true), // LD C,A / OR A / RRA
        ][self.below(5)];
        code.extend(test);
        let jump = u8::from(set) << 3 | u8::from(carry) << 4;
        // A set bit clears Z but sets the carry.
        let jump = if carry { jump ^ 0x08 } else { jump };
        if self.below(3) == 0 {
            let [low, high] = (base + start as u16).to_le_bytes();
            code.extend([0xc2 | jump, low, high]);
        } else {
            let back = start as i32 - (code.len() as i32 + 2);
            code.extend([0x20 | jump, back as u8]);
        }
    }

    /// Takes some time, often none.
    fn delay(&mut self, code: &mut Vec<u8>) {
        match self.below(6) {
            0 => code.extend([0x06, 1 + self.below(12) as u8, 0x10, 0xfe]), // DJNZ
            1 => code.extend([0x06, 200, 0x10, 0xfe]),
            2 => code.extend([0x00, 0x23, 0x2b]), // NOP / INC HL / DEC HL
            _ => {}
        }
    }

    /// Accesses to the data ports, in some order.
    fn data(&mut self, code: &mut Vec<u8>) {
        let read = [0xdb, 0xfc, 0x82, 0x57]; // IN A,(FCh) / ADD A,D / LD D,A
        let write = [0x7b, 0x3c, 0x5f, 0xd3, 0xfd]; // LD A,E / INC A / LD E,A / OUT
        if self.below(2) == 0 {
            code.extend(read);
            code.extend(write);
        } else {
            code.extend(write);
            self.delay(code);
            code.extend(read);
        }
    }

    /// Sets or clears the bit of port C that the peer reads as bit 0.
    fn signal(code: &mut Vec<u8>, set: bool) {
        code.extend([0x3e, 0x08 | u8::from(set), 0xd3, 0xff]);
    }

    fn main(&mut self) -> Vec<u8> {
        let base = Self::PLACES[self.below(4)];
        let mut body = Vec::new();
        Self::signal(&mut body, true);
        self.wait(&mut body, base, true);
        self.data(&mut body);
        self.delay(&mut body);
        Self::signal(&mut body, false);
        self.wait(&mut body, base, false);
        self.delay(&mut body);
        // LD A,D / LD (90F8h),A / LD HL,90F9h / INC (HL)
        body.extend([0x7a, 0x32, 0xf8, 0x90, 0x21, 0xf9, 0x90, 0x34]);
        let [low, high] = base.to_le_bytes();
        body.extend([0xc3, low, high]);
        // LD HL,0100h / LD DE,base / LD BC,0080h / LDIR, then EI or DI.
        let enable = [0xfb, 0xf3][self.below(2)];
        assemble(&[
            (0x00, &[0x31, 0xe0, 0x90, 0xed, 0x56, 0x18, 0x39]),
            (0x38, &[0x18, 0x26]),
            (0x40, &[0x21, 0x00, 0x01, 0x11, low, high, 0x01, 0x80, 0x00]),
            (0x49, &[0xed, 0xb0, enable, 0xc3, low, high]),
            (0x60, Self::HANDLER),
            (0x100, &body),
        ])
    }

    fn sub(&mut self) -> Vec<u8> {
        let mut code = Vec::new();
        self.wait(&mut code, 0, true);
        self.data(&mut code);
        self.delay(&mut code);
        Self::signal(&mut code, true);
        self.wait(&mut code, 0, false);
        self.delay(&mut code);
        Self::signal(&mut code, false);
        code.extend([0xc3, 0, 0]);
        code
    }
}

#[test]
fn transfers_between_waiting_cpus_match_single_steps() {
    let mut random = Transfer(0x88);
    let modes = [
        (CpuClock::Mhz4, BasicMode::V2),
        (CpuClock::Mhz8, BasicMode::V2),
        (CpuClock::Mhz8, BasicMode::V1Soft),
    ];
    for round in 0..60 {
        let (clock, basic) = modes[round % 3];
        let (main, sub) = (random.main(), random.sub());
        // Port A of either side can use a handshake mode, in which the data
        // ports signal too.
        let strobed = round % 5 == 4;
        let ports = [
            (0xff, if strobed { 0xb1 } else { 0x91 }),
            (0x64, 0),
            (0x64, 0xf0),
            (0x65, 0xff),
            (0x65, 0x87),
            (0x68, 4),
            (0x51, 0x20),
            (0x31, 0x08),
            (0xe4, 7),
            (0xe6, 3), // VRTC and the 600 Hz clock
        ];
        println!("round {round}: main {main:02X?} sub {sub:02X?}");
        let machine = assert_matches_single_steps(
            &main,
            &sub,
            clock,
            basic,
            &ports,
            &[9_999, 60_000, 131_071, 150_000],
        );
        let start = with_basic(&main, &sub, clock, basic);
        let blocks = machine
            .peek_main_memory(0x90f9)
            .wrapping_sub(start.peek_main_memory(0x90f9));
        assert!(strobed || blocks > 2, "{blocks} bytes");
    }
}

#[test]
fn an_interrupt_during_a_wait_for_the_sub_cpu_sees_the_data_of_that_time() {
    // The main CPU waits for a signal that never comes. The sub CPU keeps
    // changing the data that the interrupt handler logs at (DE).
    let main = assemble(&[
        (0x00, &[0x31, 0xe0, 0x90, 0x11, 0x00, 0x90, 0xed, 0x56]),
        (0x08, &[0xfb, 0xdb, 0xfe, 0xcb, 0x47, 0x28, 0xfa, 0x76]),
        (
            0x38,
            &[
                0xf5, 0xdb, 0xfc, 0x12, 0x1c, 0x3e, 0x2a, 0xd3, 0x45, 0x3e, 0x07, 0xd3, 0xe4, 0xf1,
                0xfb, 0xc9,
            ],
        ),
    ]);
    let sub = [0x3c, 0xd3, 0xfd, 0x18, 0xfb]; // INC A / OUT (FDh),A / JR
    for clock in [CpuClock::Mhz4, CpuClock::Mhz8] {
        // The retrace and the 600 Hz clock, or timer B through the sound chip.
        for (mask, sound) in [(0x03, 0x80), (0x00, 0x00)] {
            let ports = [
                (0xff, 0x91),
                (0x32, sound),
                (0x44, 0x26),
                (0x45, 0xff),
                (0x44, 0x27),
                (0x45, 0x2a),
                (0xe4, 7),
                (0xe6, mask),
            ];
            let machine = assert_matches_single_steps(
                &main,
                &sub,
                clock,
                BasicMode::V2,
                &ports,
                &[60_000, 131_071, 170_000],
            );
            let logged = machine.main_cpu().registers.de & 0xff;
            assert!(logged > 8, "{logged} interrupts, sound mask {sound:02X}");
        }
    }
}

/// Random programs in main RAM, which the CPU may access without decoding the
/// address, near every edge of the memory map and while ports move those edges.
struct RandomPrograms(u32);

impl RandomPrograms {
    const CODE: u16 = 0x9000;
    /// The interrupt vectors, all 9E9Eh.
    const VECTORS: u16 = 0x9d00;
    const HANDLER: u16 = 0x9e9e;
    const ADDRESSES: [u16; 16] = [
        0x0000, 0x5fff, 0x6000, 0x7fff, 0x8000, 0x83ff, 0x8400, 0xa000, 0xbffe, 0xbfff, 0xc000,
        0xefff, 0xf000, 0xf020, 0xf700, 0xfffe,
    ];
    const PORTS: [(u8, &[u8]); 24] = [
        (0x31, &[0x00, 0x02, 0x04, 0x06, 0x08, 0x0a, 0x18, 0x1c]),
        (0x31, &[0x02, 0x0a, 0x1a]),
        (0x32, &[0x00, 0x10, 0x20, 0x40, 0x80, 0x90]),
        (0x34, &[0x00, 0x07, 0x70]),
        (0x35, &[0x00, 0x80, 0x97, 0xa0]),
        (0x40, &[0x00, 0x10, 0x20]),
        (0x5c, &[0]),
        (0x5e, &[0]),
        (0x5f, &[0]),
        (0x5f, &[0]),
        (0x54, &[1, 2, 3]),
        (0x53, &[0, 1]),
        (0x70, &[0x80, 0xa0, 0xbf, 0xf0]),
        (0x71, &[0xff, 0xfe]),
        (0x78, &[0]),
        (0xe2, &[0x00, 0x01, 0x10, 0x11]),
        (0xe3, &[0, 1, 7]),
        (0xe8, &[0x12]),
        (0x44, &[0x24, 0x27, 0x07]),
        (0x45, &[0x15, 0xf8]),
        (0x68, &[0x00, 0x04]),
        (0x51, &[0x20]),
        (0xfd, &[0x5a]),
        (0xfe, &[0x10, 0xf0]),
    ];
    const INPUTS: [u8; 12] = [
        0x00, 0x09, 0x32, 0x40, 0x44, 0x46, 0x51, 0x5c, 0x70, 0xe9, 0xfc, 0xfe,
    ];

    /// CRTC parameters for 20 and 25 rows, and the shortest and longest frames.
    const GEOMETRIES: [[u8; 5]; 5] = [
        [0xce, 0x93, 0x69, 0xbe, 0x13],
        [0xce, 0x98, 0x6f, 0x58, 0x13],
        [0xce, 0x18, 0x07, 0x38, 0x93],
        [0x80, 0x00, 0x00, 0x00, 0x00],
        [0xff, 0x3f, 0x1f, 0xe0, 0x40],
    ];

    fn below(&mut self, limit: usize) -> usize {
        self.0 = self.0.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (self.0 >> 16) as usize % limit
    }

    fn pick<T: Copy>(&mut self, from: &[T]) -> T {
        from[self.below(from.len())]
    }

    fn step(&mut self, code: &mut Vec<u8>) {
        let [low, high] = self.pick(&Self::ADDRESSES).to_le_bytes();
        match self.below(16) {
            0..=4 => {
                let (port, values) = self.pick(&Self::PORTS);
                code.extend([0x3e, self.pick(values), 0xd3, port]);
            }
            5 if self.below(2) == 0 => {
                // Reset the CRTC in the middle of a frame, and often start it.
                code.extend([0x3e, 0x00, 0xd3, 0x51]);
                for parameter in self.pick(&Self::GEOMETRIES) {
                    code.extend([0x3e, parameter, 0xd3, 0x50]);
                }
                if self.below(3) != 0 {
                    code.extend([0x3e, 0x20, 0xd3, 0x51]);
                }
            }
            5 | 6 => code.extend([0xdb, self.pick(&Self::INPUTS)]),
            7 => code.extend([0x32, low, high]),  // LD (nn),A
            8 => code.extend([0x3a, low, high]),  // LD A,(nn)
            9 => code.extend([0x22, low, high]),  // LD (nn),HL
            10 => code.extend([0x2a, low, high]), // LD HL,(nn)
            11 => code.extend([0x21, low, high, 0x34]), // INC (HL)
            12 => code.extend([0xc5, 0xed, 0x5f, 0xd1]), // PUSH BC / LD A,R / POP DE
            13 => {
                // LD DE / LD HL / LD BC / LDIR into the text or beside it
                let to = self.pick(&[0xa000_u16, 0xf018, 0xbff8]).to_le_bytes();
                code.extend([0x11, to[0], to[1], 0x21, 0x00, 0x90, 0x01, 0x10, 0x00]);
                code.extend([0xed, 0xb0]);
            }
            14 => {
                // LD B,n / IN A,(p) / AND m / DJNZ, or without the count
                let port = self.pick(&[0x09, 0x40, 0x44, 0xfe]);
                code.extend([0x06, 0x30, 0xdb, port, 0xe6, 0x20, 0x10, 0xfa]);
            }
            _ => {
                // Until the retrace, with HL = A800H: IN / AND 20H / JR Z
                let body: &[u8] = self.pick(&[
                    &[0x3a, 0x00, 0xa0][..], // LD A,(A000H)
                    &[0x34],                 // INC (HL)
                    &[0x35, 0xb7],           // DEC (HL) / OR A
                    &[0xfb],                 // EI
                    &[0xf3, 0x00, 0xfb],     // DI / NOP / EI
                    &[0xed, 0x5f],           // LD A,R
                    &[0xed, 0x4f],           // LD R,A
                    &[0x3a, 0x00, 0xf0],     // LD A,(F000H)
                    &[0x77],                 // LD (HL),A
                ]);
                let back = -(body.len() as i8 + 6);
                code.extend([0x21, 0x00, 0xa8]);
                code.extend(body);
                code.extend([0xdb, 0x40, 0xe6, 0x20, 0x28, back as u8]);
            }
        }
    }

    fn program(&mut self) -> Vec<u8> {
        // Interrupts count in C and are held off for a while.
        let mut code = vec![0x31, 0x00, 0xbe, 0x3e, 0x9d, 0xed, 0x47, 0xed, 0x5e, 0xfb];
        let start = Self::CODE + code.len() as u16;
        for _ in 0..40 {
            self.step(&mut code);
        }
        let [low, high] = start.to_le_bytes();
        code.extend([0xc3, low, high]);
        code
    }

    fn load<M: Media>(&self, machine: &mut Machine<M>, code: &[u8]) {
        let mut write = |address, bytes: &[u8]| {
            for (address, &byte) in (address..).zip(bytes) {
                machine.write_main_memory(address, byte);
            }
        };
        write(Self::CODE, code);
        write(Self::VECTORS, &[0x9e; 257]);
        // PUSH AF / INC C / LD A,7 / OUT (E4H),A / POP AF / EI / RET
        write(
            Self::HANDLER,
            &[0xf5, 0x0c, 0x3e, 0x07, 0xd3, 0xe4, 0xf1, 0xfb, 0xc9],
        );
        for (port, value) in [
            (0x64, 0),
            (0x64, 0xf0),
            (0x65, 0x77),
            (0x65, 0x80),
            (0x68, 4),
            (0x51, 0x20),
            (0xe4, 7),
            (0xe6, 3),
            (0x44, 0x24),
            (0x45, 0xf0),
            (0x44, 0x27),
            (0x45, 0x15),
        ] {
            machine.write_main_port(port, value);
        }
    }

    fn machine<M: Media>(clock: CpuClock, basic: BasicMode, sub: &[u8], media: M) -> Machine<M> {
        let profile = MachineProfile {
            main_cpu_clock: clock,
            ext_ram_cards: 1,
            ..MachineProfile::default()
        };
        // Both ROMs jump to the program.
        let [low, high] = Self::CODE.to_le_bytes();
        let rom = vec![0xc3, low, high];
        let roms = RomSet {
            n88: rom.clone(),
            n80: rom,
            disk_rom: sub.to_vec(),
            ..RomSet::default()
        };
        Machine::new(profile, basic, true, roms, media)
    }
}

/// Sub CPU programs: none, one that polls the PIO, and one that writes to it.
const PEERS: [&[u8]; 3] = [
    &[],
    &[0xdb, 0xfe, 0x0f, 0x18, 0xfb],
    &[
        0x3e, 0x92, 0xd3, 0xff, 0x0c, 0x41, 0x10, 0xfe, 0x79, 0x07, 0x07, 0x07, 0x07, 0xd3, 0xfe,
        0x18, 0xf3,
    ],
];

#[test]
fn random_programs_in_ram_match_single_steps() {
    let mut random = RandomPrograms(0x88);
    let modes = [
        (CpuClock::Mhz4, BasicMode::V2),
        (CpuClock::Mhz8, BasicMode::V2),
        (CpuClock::Mhz4, BasicMode::V1Soft),
        (CpuClock::Mhz8, BasicMode::V1Hard),
    ];
    for round in 0..64 {
        let (clock, basic) = modes[round % 4];
        let sub = PEERS[round / 4 % 3];
        let program = random.program();
        let start = || {
            let mut machine = RandomPrograms::machine(clock, basic, sub, EmptyMedia);
            random.load(&mut machine, &program);
            machine
        };
        let (mut fast, mut stepped) = (start(), start());
        let (mut actual, mut expected) = (Vec::new(), Vec::new());
        for checkpoint in [40_000, 129_500, 150_000, 280_000] {
            while stepped.tick().value() < checkpoint {
                stepped.step_cpu(Cpu::Main, |s| expected.push(s)).unwrap();
            }
            fast.run_until(stepped.tick(), |s| actual.push(s)).unwrap();
            let context = format!("round {round} by {checkpoint}: {program:02X?}");
            assert_eq!(
                fast.main_cpu().registers,
                stepped.main_cpu().registers,
                "{context}"
            );
            assert_eq!(fast.main_cpu().t_states(), stepped.main_cpu().t_states());
            for region in MemoryRegion::ALL {
                let different = (0..region.size()).find(|&offset| {
                    fast.peek_region(region, offset) != stepped.peek_region(region, offset)
                });
                assert_eq!(different, None, "{region:?} {context}");
            }
            if let (Some(fast), Some(stepped)) = (fast.sub_cpu(), stepped.sub_cpu()) {
                assert_eq!(fast.registers, stepped.registers, "{context}");
            }
            assert_eq!(fast.text_dma_bytes(), stepped.text_dma_bytes(), "{context}");
            assert_eq!(fast.pending_main_irq(), stepped.pending_main_irq());
            assert!(actual == expected, "{context}");
            assert!(fast.latest_frame() == stepped.latest_frame(), "{context}");
        }
    }
}

#[test]
fn a_pending_disk_change_sees_the_same_steps_of_random_programs() {
    let mut random = RandomPrograms(0xfa);
    for round in 0..48 {
        let clock = [CpuClock::Mhz4, CpuClock::Mhz8][round % 2];
        let basic = [BasicMode::V2, BasicMode::V1Soft][round / 2 % 2];
        let program = random.program();
        let calls = |run_ahead: bool| {
            let sub = PEERS[1 + round / 4 % 2];
            let mut machine = RandomPrograms::machine(clock, basic, sub, IdleLog::default());
            random.load(&mut machine, &program);
            // No program writes to E000H. The watch keeps the CPUs from
            // running ahead.
            let watch = WriteWatch {
                space: WatchSpace::Cpu,
                start: 0xe000,
                length: 1,
            };
            let watches = if run_ahead { &[][..] } else { &[watch] };
            let hit = machine.run_frames_watched(1, watches, |_| {}).unwrap();
            assert!(hit.is_none());
            let mut calls = std::mem::take(&mut machine.media_mut().calls);
            calls.dedup();
            let ram: Vec<_> = (0..=0xffff)
                .map(|address| machine.peek_region(MemoryRegion::Ram, address))
                .collect();
            (calls, ram, machine.main_cpu().registers)
        };
        let (ahead, stepped) = (calls(true), calls(false));
        assert!(ahead == stepped, "round {round}: {program:02X?}");
    }
}
