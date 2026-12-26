use pc88_machine::{
    BasicMode, EmptyMedia, Machine, MachineProfile, MemoryLocation, MemoryRegion, RomSet,
    WatchSpace, WriteWatch,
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
