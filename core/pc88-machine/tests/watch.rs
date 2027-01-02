use pc88_machine::{
    BasicMode, Cpu, EmptyMedia, GuestTick, Machine, MachineProfile, MemoryLocation, MemoryRegion,
    RomSet, WatchSpace, WriteWatch,
};

/// Writes 41H to 9000H and 42H to 9001H, then increments 8000H onwards forever.
const PROGRAM: [u8; 18] = [
    0xf3, // 0000 DI
    0x3e, 0x41, // 0001 LD A,41H
    0x32, 0x00, 0x90, // 0003 LD (9000H),A
    0x3e, 0x42, // 0006 LD A,42H
    0x32, 0x01, 0x90, // 0008 LD (9001H),A
    0x21, 0x00, 0x80, // 000B LD HL,8000H
    0x34, // 000E INC (HL)
    0x23, // 000F INC HL
    0x18, 0xfc, // 0010 JR 000EH
];

fn machine() -> Machine {
    let mut n88 = vec![0; 0x8000];
    n88[..PROGRAM.len()].copy_from_slice(&PROGRAM);
    let roms = RomSet {
        n88,
        ..RomSet::default()
    };
    Machine::new(
        MachineProfile::default(),
        BasicMode::V2,
        true,
        roms,
        EmptyMedia,
    )
}

fn watch(space: WatchSpace, start: usize, length: usize) -> WriteWatch {
    WriteWatch {
        space,
        start,
        length,
    }
}

#[test]
fn a_watch_stops_after_the_instruction_that_writes_into_it() {
    let mut machine = machine();
    let before = machine.peek_main_memory(0x9001);
    let hit = machine
        .run_frames_watched(10, &[watch(WatchSpace::Cpu, 0x9001, 1)], |_| {})
        .unwrap()
        .expect("the program writes 9001H in its first frame");
    assert_eq!(
        (
            hit.watch,
            hit.pc,
            hit.address,
            hit.value,
            hit.before,
            hit.after
        ),
        (0, 0x0008, 0x9001, 0x42, before, 0x42)
    );
    assert_eq!(
        hit.location,
        MemoryLocation::Region(MemoryRegion::Ram, 0x9001)
    );
    assert_eq!(machine.main_cpu().registers.pc, 0x000b);
    assert_eq!(
        (hit.frame, hit.tick),
        (machine.frame_count(), machine.tick().value())
    );
}

#[test]
fn a_region_watch_reports_the_first_watch_that_covers_the_write() {
    let mut machine = machine();
    let watches = [
        watch(WatchSpace::Region(MemoryRegion::TextRam), 0, 0x1000),
        watch(WatchSpace::Region(MemoryRegion::Ram), 0x8ff0, 0x20),
    ];
    let hit = machine
        .run_frames_watched(10, &watches, |_| {})
        .unwrap()
        .unwrap();
    assert_eq!((hit.watch, hit.pc, hit.address), (1, 0x0003, 0x9000));
}

#[test]
fn reading_regions_matches_what_the_cpu_wrote() {
    let mut machine = machine();
    machine.run_frames(1, |_| {}).unwrap();
    assert_eq!(machine.peek_region(MemoryRegion::Ram, 0x9000), Some(0x41));
    assert_eq!(machine.peek_region(MemoryRegion::TextRam, 0x1000), None);
}

#[test]
fn a_watch_that_never_fires_leaves_the_run_unchanged() {
    let mut plain = machine();
    let mut watched = machine();
    let mut plain_pcm = Vec::new();
    let mut watched_pcm = Vec::new();
    plain
        .run_frames(30, |sample| plain_pcm.push(sample))
        .unwrap();
    let hit = watched
        .run_frames_watched(
            30,
            &[watch(WatchSpace::Region(MemoryRegion::GvramRed), 0, 0x4000)],
            |sample| watched_pcm.push(sample),
        )
        .unwrap();
    assert_eq!(hit, None);
    assert_eq!(watched.tick(), plain.tick());
    assert_eq!(watched.main_cpu().registers, plain.main_cpu().registers);
    assert_eq!(watched_pcm, plain_pcm);
    assert_eq!(watched.observe_frame(), plain.observe_frame());
    let ram = |machine: &Machine| -> Vec<_> {
        (0..0x10000)
            .map(|offset| machine.peek_region(MemoryRegion::Ram, offset))
            .collect()
    };
    assert_eq!(ram(&watched), ram(&plain));
}

#[test]
fn a_cpu_watch_sees_an_alu_write_that_changes_no_plane() {
    let program = [
        0xf3, // DI
        0x3e, 0x40, 0xd3, 0x32, // OUT (32H),40H: GVRAM through the ALU
        0x3e, 0x80, 0xd3, 0x35, // OUT (35H),80H: select GVRAM
        0xaf, // XOR A
        0x32, 0x00, 0xc0, // 000A LD (C000H),A
        0x18, 0xfe, // JR $
    ];
    let mut n88 = vec![0; 0x8000];
    n88[..program.len()].copy_from_slice(&program);
    let roms = RomSet {
        n88,
        ..RomSet::default()
    };
    let mut machine = Machine::new(
        MachineProfile::default(),
        BasicMode::V2,
        true,
        roms,
        EmptyMedia,
    );
    let watches = [
        watch(WatchSpace::Region(MemoryRegion::GvramBlue), 0, 1),
        watch(WatchSpace::Cpu, 0xc000, 1),
    ];
    let hit = machine
        .run_frames_watched(3, &watches, |_| {})
        .unwrap()
        .expect("the CPU wrote C000H");
    assert_eq!((hit.watch, hit.pc, hit.via_alu), (1, 0x000a, true));
}

#[test]
fn regions_have_names_and_sizes() {
    let regions = MemoryRegion::ALL.map(|region| (region.name(), region.size()));
    assert_eq!(
        regions,
        [
            ("ram", 0x10000),
            ("tvram", 0x1000),
            ("gvram-blue", 0x4000),
            ("gvram-red", 0x4000),
            ("gvram-green", 0x4000),
        ]
    );
    for region in MemoryRegion::ALL {
        assert_eq!(MemoryRegion::from_name(region.name()), Some(region));
    }
    assert_eq!(MemoryRegion::from_name("rom"), None);
    let location = MemoryLocation::Region(MemoryRegion::TextRam, 0x12);
    assert_eq!(location.to_string(), "tvram 0012");
    assert_eq!(MemoryLocation::ExtRam(0x7abc).to_string(), "ext-ram 7ABC");
}

#[test]
fn a_hit_at_the_end_of_a_frame_names_the_instruction_that_wrote() {
    // The frame ends at 144,134, during, before or after the first write.
    for before in 0..80 {
        let mut machine = machine();
        machine
            .advance_devices(GuestTick::new(144_134 - before), |_| {})
            .unwrap();
        let hit = machine
            .run_frames_watched(3, &[watch(WatchSpace::Cpu, 0x9000, 2)], |_| {})
            .unwrap()
            .unwrap();
        assert_eq!((hit.pc, hit.address), (0x0003, 0x9000), "{before}");
        assert_eq!(machine.main_cpu().registers.pc, 0x0006);
        assert_eq!(hit.frame, machine.frame_count());
    }
}

#[test]
fn single_steps_report_a_watched_write() {
    let mut machine = machine();
    let watches = [watch(WatchSpace::Region(MemoryRegion::Ram), 0x9000, 1)];
    for _ in 0..2 {
        assert_eq!(machine.step_main_watched(&watches, |_| {}).unwrap(), None);
    }
    let instruction = machine.peek_instruction(Cpu::Main).unwrap();
    assert_eq!(instruction.bytes, [0x32, 0x00, 0x90]);
    assert_eq!(machine.peek_instruction(Cpu::Sub), None);
    let hit = machine
        .step_main_watched(&watches, |_| {})
        .unwrap()
        .unwrap();
    assert_eq!((hit.pc, hit.value), (0x0003, 0x41));
}

/// Stores A at `address` after writing the ports, and returns the hits of a
/// watch on each region and on the CPU address.
fn hits(cards: u8, ports: &[(u8, u8)], address: u16) -> Vec<MemoryLocation> {
    let mut program = vec![0xf3];
    for &(port, value) in ports {
        program.extend([0x3e, value, 0xd3, port]);
    }
    let [low, high] = address.to_le_bytes();
    program.extend([0x3e, 0x99, 0x32, low, high, 0x18, 0xfe]);
    program.resize(0x8000, 0);
    let run = |space, start, length| {
        let roms = RomSet {
            n88: program.clone(),
            n80: program.clone(),
            ..RomSet::default()
        };
        let profile = MachineProfile {
            ext_ram_cards: cards,
            ..MachineProfile::default()
        };
        let mut machine = Machine::new(profile, BasicMode::V2, true, roms, EmptyMedia);
        // A byte the write changes, wherever it goes.
        let before = machine.peek_main_memory(address);
        assert_ne!(before, 0x99);
        machine
            .run_frames_watched(1, &[watch(space, start, length)], |_| {})
            .unwrap()
            .inspect(|hit| {
                assert_eq!((hit.address, hit.value), (address, 0x99));
                assert_ne!(hit.before, hit.after);
            })
    };
    let cpu = run(WatchSpace::Cpu, address.into(), 1).unwrap();
    assert!(run(WatchSpace::Cpu, usize::from(address) - 1, 1).is_none());
    let regions = MemoryRegion::ALL
        .into_iter()
        .filter_map(|region| run(WatchSpace::Region(region), 0, region.size()))
        .map(|hit| hit.location)
        .collect::<Vec<_>>();
    if regions.is_empty() {
        vec![cpu.location]
    } else {
        assert_eq!(cpu.location, regions[0]);
        regions
    }
}

#[test]
fn a_hit_names_the_memory_the_write_reached() {
    use MemoryRegion::{GvramBlue, GvramGreen, GvramRed, Ram, TextRam};
    let region = |region, offset| vec![MemoryLocation::Region(region, offset)];
    // Below 8000H, writes go to RAM under the ROM, or to extended RAM.
    assert_eq!(hits(0, &[], 0x7000), region(Ram, 0x7000));
    assert_eq!(hits(1, &[], 0x7000), region(Ram, 0x7000));
    assert_eq!(
        hits(1, &[(0xe2, 0x10), (0xe3, 2)], 0x7fff),
        [MemoryLocation::ExtRam(0x7fff)]
    );
    assert_eq!(
        hits(1, &[(0xe2, 0x10), (0xe3, 2), (0x31, 4)], 0x8000),
        region(Ram, 0x8000)
    );
    // Through the text window.
    assert_eq!(hits(0, &[(0x70, 0x91)], 0x8004), region(Ram, 0x9104));
    assert_eq!(hits(0, &[(0x5e, 0)], 0xc123), region(GvramGreen, 0x123));
    assert_eq!(hits(0, &[(0x5e, 0)], 0xbfff), region(Ram, 0xbfff));
    assert_eq!(hits(0, &[], 0xc123), region(Ram, 0xc123));
    assert_eq!(hits(0, &[], 0xf123), region(TextRam, 0x123));
    assert_eq!(hits(0, &[(0x32, 0x10)], 0xf123), region(Ram, 0xf123));
    // The ALU sets blue and green and leaves red.
    assert_eq!(
        hits(0, &[(0x32, 0x40), (0x34, 0x27), (0x35, 0x80)], 0xc123),
        [
            MemoryLocation::Region(GvramBlue, 0x123),
            MemoryLocation::Region(GvramGreen, 0x123)
        ]
    );
    assert_eq!(hits(0, &[(0x5d, 0)], 0xffff), region(GvramRed, 0x3fff));
}

#[test]
fn only_a_write_through_the_alu_is_marked_so() {
    for (ports, via_alu) in [
        (&[(0x32, 0x40), (0x35, 0x80)][..], true),
        // GVRAM directly, and main RAM in the extended mode.
        (&[(0x5c, 0)], false),
        (&[(0x32, 0x40), (0x35, 0)], false),
        (&[(0x32, 0x20), (0x35, 0x80), (0x5c, 0)], false),
    ] {
        for (address, via_alu) in [(0xc000_u16, via_alu), (0xbfff, false)] {
            let mut machine = machine();
            for &(port, value) in ports {
                machine.write_main_port(port, value);
            }
            let program = [0x32, address as u8, (address >> 8) as u8, 0x18, 0xfe];
            for (at, byte) in (0xa000..).zip(program) {
                machine.write_main_memory(at, byte);
            }
            machine.write_main_port(0x31, 0x02);
            // JP A000H in the RAM that now lies at 0.
            for (at, byte) in (0..).zip([0xc3, 0x00, 0xa0]) {
                machine.write_main_memory(at, byte);
            }
            let hit = machine
                .run_frames_watched(1, &[watch(WatchSpace::Cpu, address.into(), 1)], |_| {})
                .unwrap()
                .unwrap();
            assert_eq!(hit.via_alu, via_alu, "{ports:02X?} {address:04X}");
        }
    }
}
