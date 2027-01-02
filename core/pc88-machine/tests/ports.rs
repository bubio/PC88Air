//! Main-CPU ports, the memory map they select and the WAIT it costs, compared
//! with Bubilator88Core's `Pc88Bus`.

use pc88_irq::Source;
use pc88_machine::{
    BasicMode, Calendar, CpuClock, EmptyMedia, GuestTick, Machine, MachineProfile, MemoryRegion,
    Monitor, RomSet,
};
use pc88_z80::bus::BusCycle;

fn machine_with(profile: MachineProfile, basic: BasicMode, roms: RomSet) -> Machine {
    Machine::new(profile, basic, true, roms, EmptyMedia)
}

fn machine() -> Machine {
    machine_with(MachineProfile::default(), BasicMode::V2, RomSet::default())
}

fn advance_to(machine: &mut Machine, tick: u64) {
    machine
        .advance_devices(GuestTick::new(tick), |_| {})
        .unwrap();
}

#[test]
fn dip_switch_ports_report_the_basic_mode() {
    for (basic, switches) in [
        (BasicMode::N, [0xc2, 0xb9]),
        (BasicMode::V1Soft, [0xc3, 0xb9]),
        (BasicMode::V1Hard, [0xc3, 0xf9]),
        (BasicMode::V2, [0xc3, 0x79]),
    ] {
        let mut machine = machine_with(MachineProfile::default(), basic, RomSet::default());
        let read = [0x30, 0x31].map(|port| machine.read_main_port(port));
        assert_eq!(read, switches, "{basic:?}");
    }
}

#[test]
fn port_40_reports_the_monitor_and_the_boot_source() {
    for (monitor, bits) in [(Monitor::Khz24, 0), (Monitor::Khz15, 2)] {
        for (rom_boot, boot) in [(false, 0), (true, 8)] {
            let profile = MachineProfile {
                monitor,
                ..MachineProfile::default()
            };
            let mut machine = Machine::new(
                profile,
                BasicMode::V2,
                rom_boot,
                RomSet::default(),
                EmptyMedia,
            );
            assert_eq!(machine.read_main_port(0x40), 0xc4 | bits | boot);
        }
    }
}

#[test]
fn port_6e_reports_the_cpu_clock() {
    for (main_cpu_clock, value) in [(CpuClock::Mhz4, 0x80), (CpuClock::Mhz8, 0)] {
        let profile = MachineProfile {
            main_cpu_clock,
            ..MachineProfile::default()
        };
        let mut machine = machine_with(profile, BasicMode::V2, RomSet::default());
        assert_eq!(machine.read_main_port(0x6e), value);
    }
    assert_eq!(CpuClock::Mhz4.frequency(), 3_993_624);
    assert_eq!(CpuClock::Mhz8.frequency(), 7_987_248);
}

#[test]
fn registers_read_back_what_was_written() {
    let mut machine = machine();
    assert_eq!(machine.read_main_port(0x71), 0xff);
    for port in [0x32, 0x70, 0x71] {
        for value in [0xa5, 0x5a] {
            machine.write_main_port(port, value);
            assert_eq!(machine.read_main_port(port), value, "{port:02X}");
        }
    }
    // Port 78h moves the text window by one page and wraps.
    machine.write_main_port(0x70, 0xfe);
    let windows: Vec<_> = (0..3)
        .map(|_| {
            machine.write_main_port(0x78, 0);
            machine.read_main_port(0x70)
        })
        .collect();
    assert_eq!(windows, [0xff, 0x00, 0x01]);
}

#[test]
fn sound_crtc_dma_and_serial_ports_reach_their_devices() {
    let mut machine = machine();
    // An SSG register of the main bank, and the ADPCM limit through both banks'
    // address latches, which must stay apart.
    machine.write_main_port(0x44, 2);
    machine.write_main_port(0x46, 8);
    machine.write_main_port(0x45, 0x5c);
    assert_eq!(machine.read_main_port(0x45), 0x5c);
    assert_eq!(machine.read_main_port(0x44) & 3, 0);
    assert_eq!(machine.read_main_port(0x46) & 3, 0);

    assert_eq!(machine.read_main_port(0x50), 0);
    assert_eq!(machine.read_main_port(0x51), 0);
    machine.write_main_port(0x51, 0x20);
    assert_eq!(machine.read_main_port(0x51), 0x10);

    machine.write_main_port(0x64, 0x34);
    machine.write_main_port(0x64, 0xf2);
    let address = [0; 2].map(|_| machine.read_main_port(0x64));
    assert_eq!(address, [0x34, 0xf2]);

    // No serial byte has arrived, and the transmitter is idle.
    assert_eq!(machine.read_main_port(0x20), 0);
    assert_eq!(machine.read_main_port(0x21), 0x05);
}

#[test]
fn each_kanji_rom_has_its_own_address() {
    let rom = |seed: u8| (0..=255).map(|byte: u8| byte ^ seed).collect::<Vec<_>>();
    let roms = RomSet {
        kanji: [[rom(0), rom(1)].concat(), [rom(2), rom(3)].concat()],
        ..RomSet::default()
    };
    let mut machine = machine_with(MachineProfile::default(), BasicMode::V2, roms);
    // Words 0012h and 0081h: the even byte is the left half.
    for (port, value) in [(0xe8, 0x12), (0xe9, 0), (0xec, 0x81), (0xed, 0)] {
        machine.write_main_port(port, value);
    }
    let halves = [0xe9, 0xe8, 0xed, 0xec].map(|port| machine.read_main_port(port));
    assert_eq!(halves, [0x24, 0x25, 0x02 ^ 3, 0x03 ^ 3]);
    // The high byte is a part of the address.
    machine.write_main_port(0xed, 1);
    assert_eq!(machine.read_main_port(0xed), 0xff);
    machine.write_main_port(0xe9, 1);
    assert_eq!(machine.read_main_port(0xe9), 0xff);
    assert_eq!(machine.read_main_port(0xec), 0xff);
}

#[test]
fn interrupt_ports_set_the_level_and_the_enabled_sources() {
    let mut machine = machine();
    machine.write_main_port(0xe6, 2);
    advance_to(&mut machine, 130_000);
    assert_eq!(machine.pending_main_irq(), Some(Source::VerticalRetrace));
    machine.write_main_port(0xe4, 1);
    assert_eq!(machine.pending_main_irq(), None);
    machine.write_main_port(0xe4, 2);
    assert_eq!(machine.pending_main_irq(), Some(Source::VerticalRetrace));
}

/// Strobes a command into the calendar chip.
fn calendar_command(machine: &mut Machine, command: u8) {
    machine.write_main_port(0x10, command);
    machine.write_main_port(0x40, 2);
    machine.write_main_port(0x40, 0);
}

#[test]
fn the_calendar_acts_when_the_strobe_falls_and_the_clock_rises() {
    let mut machine = machine();
    let calendar = Calendar {
        year: 87,
        month: 11,
        day: 25,
        weekday: 3,
        hour: 13,
        minute: 47,
        second: 1,
    };
    assert!(machine.set_calendar(calendar));
    let output = |machine: &mut Machine| machine.read_main_port(0x40) & 0x10 != 0;
    calendar_command(&mut machine, 3);
    // The second is 01: the first bit is set and the next is clear.
    machine.write_main_port(0x10, 1);
    machine.write_main_port(0x40, 2);
    machine.write_main_port(0x40, 0);
    assert!(output(&mut machine));
    machine.write_main_port(0x40, 4);
    assert!(!output(&mut machine));
    machine.write_main_port(0x40, 0);
    assert!(!output(&mut machine));
    // The command is the one on the lines when the strobe falls.
    machine.write_main_port(0x10, 0);
    machine.write_main_port(0x40, 2);
    machine.write_main_port(0x10, 3);
    machine.write_main_port(0x40, 0);
    calendar_command(&mut machine, 1);
    assert!(output(&mut machine));
}

/// Shifts 40 bits through the calendar and returns those that came out.
fn shift_calendar(machine: &mut Machine, input: u64) -> u64 {
    calendar_command(machine, 1);
    (0..40).fold(0, |output, bit| {
        let data = u8::from(machine.read_main_port(0x40) & 0x10 != 0);
        // C0-C2 may change while the data is clocked.
        machine.write_main_port(0x10, ((input >> bit) as u8 & 1) << 3);
        machine.write_main_port(0x40, 4);
        machine.write_main_port(0x40, 0);
        output | (u64::from(data) << bit)
    })
}

#[test]
fn the_calendar_is_read_and_set_through_ports_10_and_40() {
    let mut machine = machine();
    let calendar = Calendar {
        year: 87,
        month: 11,
        day: 25,
        weekday: 3,
        hour: 13,
        minute: 47,
        second: 9,
    };
    assert!(!machine.set_calendar(Calendar {
        month: 13,
        ..calendar
    }));
    assert!(machine.set_calendar(calendar));
    calendar_command(&mut machine, 3);
    assert_eq!(shift_calendar(&mut machine, 0), 0xb3_25_13_47_09);

    shift_calendar(&mut machine, 0x46_01_23_58_36);
    calendar_command(&mut machine, 2);
    calendar_command(&mut machine, 3);
    assert_eq!(shift_calendar(&mut machine, 0), 0x46_01_23_58_36);
}

#[test]
fn the_beep_is_a_2400_hz_square_and_port_40_bit_7_a_level() {
    for (control, levels) in [(0x20, [1024, -1024]), (0xa0, [1536, -512])] {
        let mut machine = machine();
        machine.write_main_port(0x40, control);
        let mut samples = Vec::new();
        machine
            .advance_devices(GuestTick::new(400_000), |sample| samples.push(sample))
            .unwrap();
        for sample in &samples {
            // Half a period is 7,987,248 / 4,800 ticks.
            let half = sample.tick.value() * 4800 / 7_987_248;
            let level = levels[(half % 2) as usize];
            assert_eq!((sample.left, sample.right), (level, level));
        }
        assert!(samples.len() > 2000);
    }
}

#[test]
fn devices_may_be_advanced_by_nothing_but_not_back() {
    let mut machine = machine();
    advance_to(&mut machine, 1000);
    advance_to(&mut machine, 1000);
    assert_eq!(machine.tick().value(), 1000);
    assert!(
        machine
            .advance_devices(GuestTick::new(999), |_| {})
            .is_err()
    );
}

#[test]
fn rom_regions_end_where_ram_begins() {
    let mut roms = RomSet {
        n88: vec![0x88; 0x8000],
        n80: vec![0x80; 0x8000],
        ..RomSet::default()
    };
    // An empty extension socket is an open bus, but only under N88-BASIC.
    let mut machine = machine_with(MachineProfile::default(), BasicMode::V2, roms.clone());
    machine.write_main_port(0x71, 0xfe);
    let read = |machine: &mut Machine| {
        [0x5fff, 0x6000, 0x7fff].map(|address| machine.read_main_memory(address))
    };
    assert_eq!(read(&mut machine), [0x88, 0xff, 0xff]);
    machine.write_main_port(0x31, 4);
    assert_eq!(read(&mut machine), [0x80; 3]);

    // Bits 7-1 select slots outside, even where an extension ROM is loaded.
    roms.extensions[0] = vec![0xe0; 0x2000];
    let mut machine = machine_with(MachineProfile::default(), BasicMode::V2, roms);
    machine.write_main_port(0x71, 0xfe);
    assert_eq!(read(&mut machine), [0x88, 0xe0, 0xe0]);
    machine.write_main_port(0x71, 0xfd);
    assert_eq!(read(&mut machine), [0x88, 0xff, 0xff]);
    machine.write_main_port(0x71, 0xff);
    assert_eq!(read(&mut machine), [0x88; 3]);

    // The text window follows the ROM at 8000h, up to 83FFh.
    machine.write_main_port(0x70, 0x90);
    for (address, value) in [(0x9000, 1), (0x93ff, 2), (0x8400, 3)] {
        machine.write_main_memory(address, value);
    }
    let window = [0x8000, 0x83ff, 0x8400].map(|address| machine.read_main_memory(address));
    assert_eq!(window, [1, 2, 3]);
    // With 64 KB of RAM or N-BASIC selected, there is no window.
    for port31 in [2, 4] {
        machine.write_main_port(0x31, 0);
        machine.write_main_port(0x70, 0x80);
        machine.write_main_memory(0x8000, port31);
        machine.write_main_port(0x70, 0x90);
        machine.write_main_port(0x31, port31);
        assert_eq!(machine.read_main_memory(0x8000), port31);
    }
}

#[test]
fn extended_ram_ends_at_7fff_and_banks_follow_each_other() {
    let profile = MachineProfile {
        ext_ram_cards: 8,
        ..MachineProfile::default()
    };
    let mut machine = machine_with(profile, BasicMode::V2, RomSet::default());
    assert_eq!(machine.read_main_port(0xe2), 0xff);
    machine.write_main_port(0x31, 2); // 64 KB of RAM, no text window
    machine.write_main_port(0xe2, 0x11);
    assert_eq!(machine.read_main_port(0xe2), 0xee);
    // Ports values of banks 7, 8 and 31, the last one.
    for (index, bank) in [0xf7, 0x10, 0x37].into_iter().enumerate() {
        machine.write_main_port(0xe3, bank);
        assert_eq!(machine.read_main_port(0xe3), bank);
        let value = 0x10 + index as u8;
        machine.write_main_memory(0x7fff, value);
        machine.write_main_memory(0x8000, value + 0x20);
        machine.write_main_memory(0, value + 0x40);
    }
    for (index, bank) in [0xf7, 0x10, 0x37].into_iter().enumerate() {
        machine.write_main_port(0xe3, bank);
        let bytes = [0x7fff, 0x8000, 0].map(|address| machine.read_main_memory(address));
        assert_eq!(bytes, [0x10 + index as u8, 0x32, 0x50 + index as u8]);
    }
    assert_eq!(machine.peek_region(MemoryRegion::Ram, 0x8000), Some(0x32));
}

#[test]
fn extended_graphics_access_without_the_alu_reaches_main_ram() {
    let mut machine = machine();
    machine.write_main_port(0x5d, 0);
    // Entering the mode drops the plane selection. Without GAM, the CPU sees
    // main RAM, whatever the other ALU control bits are.
    machine.write_main_port(0x32, 0x40);
    machine.write_main_port(0x35, 0x7f);
    machine.write_main_memory(0xc000, 0x5a);
    assert_eq!(machine.peek_region(MemoryRegion::Ram, 0xc000), Some(0x5a));
    machine.write_main_port(0x32, 0);
    assert_eq!(machine.read_main_port(0x5c), 0xf8);
}

/// Bubilator88Core's `addMainWait`, `addTvramWait`, `addGvramWait` and
/// `addM1Wait`.
struct WaitCase {
    basic: BasicMode,
    fast: bool,
    dip: bool,
    monitor: Monitor,
    graphics_on: bool,
    retrace: bool,
    high_speed_graphics: bool,
    graphics_selected: bool,
    text_ram: bool,
}

impl WaitCase {
    fn expected(&self, address: u16, read: bool, m1: bool) -> u64 {
        let standard = matches!(self.basic, BasicMode::N | BasicMode::V1Soft);
        let held = self.graphics_on && standard && !self.high_speed_graphics && !self.retrace;
        let access = match (self.fast, self.monitor) {
            (true, Monitor::Khz24) => 141,
            (true, Monitor::Khz15) => 90,
            (false, Monitor::Khz24) => 114,
            (false, Monitor::Khz15) => 68,
        };
        let slow_read = u64::from(self.dip && read);
        let mut wait = if address >= 0xc000 && self.graphics_selected {
            if !self.graphics_on {
                if self.fast { 3 } else { slow_read }
            } else if held {
                access
            } else if self.fast {
                if self.retrace { 3 } else { 5 }
            } else {
                if self.retrace { 0 } else { 2 }
            }
        } else if address >= 0xf000 && (self.text_ram || standard) {
            match (self.fast, read) {
                (true, true) => 2,
                (true, false) => 1,
                (false, _) => slow_read,
            }
        } else if self.fast {
            1 + u64::from(self.dip)
        } else {
            slow_read
        };
        if m1 && !self.fast && !self.dip {
            let text = address >= 0xf000 && !self.graphics_selected && self.text_ram;
            wait += u64::from(standard || text);
        }
        if m1 && self.graphics_selected && held {
            wait += access * 3 / 10;
        }
        wait
    }

    fn machine(&self) -> Machine {
        let profile = MachineProfile {
            main_cpu_clock: if self.fast {
                CpuClock::Mhz8
            } else {
                CpuClock::Mhz4
            },
            memory_wait: self.dip,
            monitor: self.monitor,
            ..MachineProfile::default()
        };
        let mut machine = machine_with(profile, self.basic, RomSet::default());
        let retrace_at = match self.monitor {
            Monitor::Khz24 => 135_000,
            Monitor::Khz15 => 110_000,
        };
        advance_to(&mut machine, if self.retrace { retrace_at } else { 1000 });
        assert_eq!(machine.read_main_port(0x40) & 0x20 != 0, self.retrace);
        for (port, value) in [
            (0x31, u8::from(self.graphics_on) << 3),
            (0x40, u8::from(self.high_speed_graphics) << 4),
            (0x32, u8::from(!self.text_ram) << 4),
            (if self.graphics_selected { 0x5d } else { 0x5f }, 0),
        ] {
            machine.write_main_port(port, value);
        }
        machine
    }
}

#[test]
fn waits_follow_the_mode_the_clock_and_the_display() {
    let modes = [
        BasicMode::N,
        BasicMode::V1Soft,
        BasicMode::V1Hard,
        BasicMode::V2,
    ];
    for basic in modes {
        for monitor in [Monitor::Khz24, Monitor::Khz15] {
            for bits in 0..1 << 7 {
                let bit = |index| bits & (1 << index) != 0;
                let case = WaitCase {
                    basic,
                    monitor,
                    fast: bit(0),
                    dip: bit(1),
                    graphics_on: bit(2),
                    retrace: bit(3),
                    high_speed_graphics: bit(4),
                    graphics_selected: bit(5),
                    text_ram: bit(6),
                };
                let machine = case.machine();
                for address in [0, 0x7fff, 0x8000, 0xbfff, 0xc000, 0xefff, 0xf000, 0xffff] {
                    for (cycle, read, m1) in [
                        (BusCycle::OpcodeFetch(address), true, true),
                        (BusCycle::MemoryRead(address), true, false),
                        (BusCycle::MemoryWrite { address, value: 0 }, false, false),
                    ] {
                        assert_eq!(
                            machine.main_wait_tstates(cycle),
                            case.expected(address, read, m1),
                            "{basic:?} {monitor:?} {bits:07b} {cycle:?}"
                        );
                    }
                }
                assert_eq!(machine.main_wait_tstates(BusCycle::IoRead(0)), 0);
            }
        }
    }
}

/// Bubilator88Core's `powerOnRAMInit`, step by step.
fn main_ram_at_power_on() -> Vec<u8> {
    let mut ram = vec![0; 0x10000];
    for page in (0..0x4000).step_by(0x100) {
        let high = matches!(page & 0x0d00, 0x0100 | 0x0c00)
            || (page & 0x0f00 == 0x0500 && page & 0x2000 == 0)
            || (page & 0x0f00 == 0x0a00 && page & 0x3000 != 0);
        for offset in 0..0x100 {
            // Stripes of 16 bytes, inverted in every other block of 64.
            let inverted = (offset / 16 + offset / 64) % 2 != 0;
            ram[page + offset] = if high != inverted { 0xff } else { 0 };
        }
    }
    for address in 0x4000..0x8000 {
        ram[address] = !ram[address - 0x4000];
    }
    for page in 0..0x80 {
        let source = (0x7f - page) * 0x100;
        ram.copy_within(source..source + 0x100, 0x8000 + page * 0x100);
    }
    ram[0xff00..0xffff].fill(0xff);
    ram[0xffff] = 0;
    ram[0xe6c0..0xe6c3].copy_from_slice(&[1, 0, 1]);
    ram[0xeb07..0xeb09].fill(0xff);
    ram
}

#[test]
fn main_ram_starts_with_the_striped_pattern() {
    let machine = machine();
    let ram: Vec<_> = (0..0x10000)
        .map(|offset| machine.peek_region(MemoryRegion::Ram, offset).unwrap())
        .collect();
    let expected = main_ram_at_power_on();
    let difference = ram.iter().zip(&expected).position(|(a, b)| a != b);
    assert_eq!(difference, None);
}

#[test]
fn sub_ram_starts_with_the_striped_pattern() {
    // `SubBus.initTable` of Bubilator88Core, one digit per page from 2000h.
    const PAGES: &[u8] = b"0101030000101010\
                           0101000000101010\
                           1010101111110101\
                           1010101111310101\
                           1010121111010101\
                           1010111111010101";
    // `initPattern`: a byte per 16 addresses.
    const PATTERN: [u8; 16] = [
        0x00, 0xff, 0x00, 0xff, 0xff, 0x00, 0xff, 0x00, 0x00, 0xff, 0x00, 0xff, 0xff, 0x00, 0xff,
        0x00,
    ];
    const MASKS: [u8; 4] = [0xf0, 0x0f, 0xff, 0x00];
    let machine = machine();
    for (page, class) in PAGES.iter().enumerate() {
        let mask = MASKS[usize::from(class - b'0')];
        for offset in 0..0x100 {
            let address = 0x2000 + page * 0x100 + offset;
            assert_eq!(
                machine.read_sub_memory(address as u16),
                PATTERN[offset / 16] ^ mask,
                "{address:04X}"
            );
        }
    }
}

#[test]
fn unmasking_requests_a_sound_irq_that_is_still_held() {
    let mut machine = machine();
    machine.write_main_port(0xe4, 7);
    machine.write_main_port(0x32, 0x80);
    for (register, value) in [(0x24, 0xff), (0x25, 0x03), (0x27, 0x05)] {
        machine.write_main_port(0x44, register);
        machine.write_main_port(0x45, value);
    }
    advance_to(&mut machine, 20_000);
    assert_eq!(machine.pending_main_irq(), None);
    machine.write_main_port(0x32, 0x80);
    assert_eq!(machine.pending_main_irq(), None);
    machine.write_main_port(0x32, 0x00);
    assert_eq!(machine.pending_main_irq(), Some(Source::SoundTimer));
}

#[test]
fn port_32_deselects_a_graphics_plane_only_for_the_extended_mode() {
    let mut machine = machine();
    machine.write_main_memory(0xc000, 0x12);
    machine.write_main_port(0x5c, 0);
    machine.write_main_memory(0xc000, 0x34);
    for value in [0x00, 0x20, 0x80] {
        machine.write_main_port(0x32, value);
        assert_eq!(machine.read_main_memory(0xc000), 0x34, "{value:02X}");
    }
}

#[test]
fn ports_11_to_1f_and_22_to_2f_repeat_those_before_them() {
    // What the calendar sends back after its bits were shifted in.
    let shifted = |port| {
        let mut machine = machine();
        machine.write_main_port(port, 1);
        for strobe in [2, 0] {
            machine.write_main_port(0x40, strobe);
        }
        let mut output = [false; 96];
        for (clock, bit) in output.iter_mut().enumerate() {
            *bit = machine.read_main_port(0x40) & 0x10 != 0;
            machine.write_main_port(port, u8::from(clock % 3 == 0) << 3 | 1);
            for level in [4, 0] {
                machine.write_main_port(0x40, level);
            }
        }
        output
    };
    let expected = shifted(0x10);
    assert!(expected[60..].windows(3).all(|bits| bits.contains(&true)));
    for alias in 0x11..=0x1f {
        assert_eq!(shifted(alias), expected, "{alias:02x}");
        assert_eq!(machine().read_main_port(alias), 0xff);
    }
    // The serial port's data, then its status.
    for alias in 0x22..=0x2f {
        let expected = [0, 0x05][usize::from(alias & 1)];
        assert_eq!(machine().read_main_port(alias), expected, "{alias:02x}");
    }
}
