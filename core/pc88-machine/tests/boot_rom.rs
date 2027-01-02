use pc88_machine::{
    BasicMode, CpuClock, D88Container, DiskMedia, ImageRef, Machine, MachineProfile, RomSet,
};

const MARKER: u16 = 0xc100;

/// A disk whose first sector stores 5Ah at `MARKER` and halts.
fn boot_disk() -> Vec<u8> {
    let mut bytes = vec![0; 0x2b0 + 16 + 256];
    let len = bytes.len() as u32;
    bytes[0x1c..0x20].copy_from_slice(&len.to_le_bytes());
    bytes[0x20..0x24].copy_from_slice(&0x2b0_u32.to_le_bytes());
    bytes[0x2b0..0x2b6].copy_from_slice(&[0, 0, 1, 1, 1, 0]);
    bytes[0x2be..0x2c0].copy_from_slice(&256_u16.to_le_bytes());
    // LD A,5Ah; LD (C100h),A; HALT, with a byte to check at the very end.
    bytes[0x2c0..0x2c6].copy_from_slice(&[0x3e, 0x5a, 0x32, 0x00, 0xc1, 0x76]);
    bytes[0x3bf] = 0xa5;
    bytes
}

/// A formatted image with no sectors.
fn empty_disk() -> Vec<u8> {
    let mut bytes = vec![0; 0x2b0];
    bytes[0x1c..0x20].copy_from_slice(&0x2b0_u32.to_le_bytes());
    bytes
}

fn machine(basic: BasicMode, clock: CpuClock) -> Machine<DiskMedia> {
    let profile = MachineProfile {
        main_cpu_clock: clock,
        ..MachineProfile::default()
    };
    Machine::new(
        profile,
        basic,
        true,
        RomSet::builtin_boot(),
        DiskMedia::default(),
    )
}

fn insert(machine: &mut Machine<DiskMedia>, disk: Vec<u8>) {
    let media = machine.media_mut();
    let container = media.add(D88Container::parse(disk).unwrap());
    media.set_mount(
        1,
        Some(ImageRef {
            container,
            image_index: 0,
        }),
    );
}

/// Text of a screen row, read from text RAM.
fn row(machine: &mut Machine<DiskMedia>, row: u16) -> String {
    (0..80)
        .map(|column| machine.read_main_memory(0xf3c8 + row * 120 + column))
        .map(|byte| if byte == 0 { ' ' } else { char::from(byte) })
        .collect::<String>()
        .trim()
        .to_owned()
}

#[test]
fn builtin_boot_rom_runs_the_first_sector_in_every_mode() {
    for basic in [
        BasicMode::V2,
        BasicMode::V1Hard,
        BasicMode::V1Soft,
        BasicMode::N,
    ] {
        for clock in [CpuClock::Mhz4, CpuClock::Mhz8] {
            let mut machine = machine(basic, clock);
            insert(&mut machine, boot_disk());
            machine.run_frames(30, |_| {}).unwrap();
            assert!(machine.main_cpu().halted(), "{basic:?} {clock:?}");
            assert_eq!(machine.read_main_memory(MARKER), 0x5a);
            assert_eq!(machine.read_main_memory(0xc0ff), 0xa5);
        }
    }
}

#[test]
fn builtin_boot_rom_asks_for_a_disk_and_starts_it_when_inserted() {
    let mut machine = machine(BasicMode::V2, CpuClock::Mhz4);
    machine.run_frames(30, |_| {}).unwrap();
    assert_eq!(row(&mut machine, 11), "PC88Air built-in boot ROM");
    assert_eq!(
        row(&mut machine, 13),
        "Drop a D88 disk image on this window."
    );
    let frame = machine.latest_frame().unwrap();
    assert!(frame.to_rgb8().iter().any(|&value| value != 0));

    insert(&mut machine, boot_disk());
    machine.run_frames(30, |_| {}).unwrap();
    assert_eq!(machine.read_main_memory(MARKER), 0x5a);
    assert_eq!(row(&mut machine, 13), "");
}

#[test]
fn builtin_boot_rom_reports_an_unreadable_disk_and_accepts_the_next_one() {
    let mut machine = machine(BasicMode::V2, CpuClock::Mhz4);
    insert(&mut machine, empty_disk());
    machine.run_frames(30, |_| {}).unwrap();
    assert_eq!(row(&mut machine, 13), "Cannot read the disk in drive 1.");

    machine.media_mut().set_mount(1, None);
    machine.run_frames(30, |_| {}).unwrap();
    assert_eq!(
        row(&mut machine, 13),
        "Drop a D88 disk image on this window."
    );
    insert(&mut machine, boot_disk());
    machine.run_frames(30, |_| {}).unwrap();
    assert_eq!(machine.read_main_memory(MARKER), 0x5a);
}
