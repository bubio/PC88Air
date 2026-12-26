#[path = "support/reference_case.rs"]
pub mod reference_case;

use pc88_irq::Source;
use pc88_machine::{
    BasicMode, Cpu, CpuClock, D88Container, DiskMedia, DiskRoute, GUEST_HZ, GuestTick, ImageRef,
    Machine, MachineProfile, MountStatus, RomSet,
};
use reference_case::{halt_rom, single_sector_d88};

/// Guest time a replaced disk takes to reach its drive.
const SWAP_EMPTY_TICKS: u64 = GUEST_HZ / 2;

fn finish_swap(machine: &mut Machine<DiskMedia>) {
    let inserted = machine.tick().checked_advance(SWAP_EMPTY_TICKS).unwrap();
    machine.run_until(inserted, |_| {}).unwrap();
}

fn add_disk(media: &mut DiskMedia, marker: u8, protected: bool) -> ImageRef {
    let disk = D88Container::parse(single_sector_d88(marker, protected)).unwrap();
    ImageRef {
        container: media.add(disk),
        image_index: 0,
    }
}

fn machine(disk_rom: Vec<u8>, rom_boot: bool, profile: MachineProfile) -> Machine<DiskMedia> {
    let mut media = DiskMedia::default();
    let disk2 = add_disk(&mut media, 0x22, false);
    let disk1 = add_disk(&mut media, 0x11, false);
    assert!(media.set_mount(1, Some(disk1)));
    assert!(media.set_mount(2, Some(disk2)));
    let roms = RomSet {
        n88: halt_rom(),
        disk_rom,
        ..RomSet::default()
    };
    Machine::new(profile, BasicMode::V2, rom_boot, roms, media)
}

fn put(machine: &mut Machine<DiskMedia>, data: u8) {
    machine.write_main_port(0xfd, data);
    machine.write_main_port(0xff, 9);
    assert_ne!(machine.read_main_port(0xfe) & 4, 0);
    machine.write_main_port(0xff, 8);
    assert_eq!(machine.read_main_port(0xfe) & 4, 0);
}

fn command(machine: &mut Machine<DiskMedia>, opcode: u8, params: &[u8]) {
    machine.write_main_port(0xff, 0x0f);
    assert_ne!(machine.read_main_port(0xfe) & 2, 0);
    machine.write_main_port(0xff, 0x0e);
    put(machine, opcode);
    for &param in params {
        put(machine, param);
    }
}

fn get(machine: &mut Machine<DiskMedia>) -> Option<u8> {
    machine.write_main_port(0xff, 0x0b);
    let value = (machine.read_main_port(0xfe) & 1 != 0).then(|| machine.read_main_port(0xfc));
    machine.write_main_port(0xff, 0x0a);
    if value.is_some() {
        machine.write_main_port(0xff, 0x0d);
        assert_eq!(machine.read_main_port(0xfe) & 1, 0);
        machine.write_main_port(0xff, 0x0c);
    }
    value
}

fn response(machine: &mut Machine<DiskMedia>, opcode: u8, params: &[u8]) -> Vec<u8> {
    command(machine, opcode, params);
    std::iter::from_fn(|| get(machine)).take(257).collect()
}

fn status(machine: &mut Machine<DiskMedia>) -> u8 {
    let data = response(machine, 6, &[]);
    assert_eq!(data.len(), 1);
    data[0]
}

#[test]
fn legacy_boot_and_both_drives_follow_the_pio_contract() {
    // Missing and empty ROM inputs both resolve to an empty ROM buffer.
    let mut missing = machine(RomSet::default().disk_rom, false, MachineProfile::default());
    let mut empty = machine(
        Box::<[u8]>::default().into_vec(),
        false,
        MachineProfile::default(),
    );
    for disk in [&mut missing, &mut empty] {
        assert_eq!(disk.disk_route(), DiskRoute::Compatibility);
        assert!(disk.sub_cpu().is_none());
        assert_eq!(disk.read_main_port(0x40) & 8, 0);
        disk.write_main_port(0xff, 0x99);
        assert_eq!(response(disk, 7, &[]), [0x30]);
        for transfer in [3, 0x12] {
            command(disk, 0x10, &[]);
            assert_eq!(status(disk), 0xc0);
            assert_eq!(response(disk, transfer, &[]), [0x11; 256]);
        }
        for unit in 0..2 {
            assert_eq!(response(disk, 0x23, &[unit]), [0]);
            assert_eq!(response(disk, 0x14, &[unit]), [0x38 | unit]);
            command(disk, 2, &[1, unit, 0, 1]);
            assert_eq!(status(disk), 0xc0);
            assert_eq!(response(disk, 3, &[]), [0x11 * (unit + 1); 256]);
            for opcode in [1, 0x11] {
                command(disk, opcode, &[1, unit, 0, 1]);
                assert!(disk.drive_busy(unit));
                for _ in 0..256 {
                    put(disk, opcode + unit);
                }
                assert!(!disk.drive_busy(unit));
                assert_eq!(status(disk), 0x80);
                command(disk, 2, &[1, unit, 0, 1]);
                assert_eq!(response(disk, 0x12, &[]), [opcode + unit; 256]);
            }

            let protected = add_disk(disk.media_mut(), 0x55, true);
            let before = disk
                .media()
                .container(protected.container)
                .unwrap()
                .bytes()
                .to_vec();
            assert_eq!(
                disk.request_mount(unit + 1, Some(protected)),
                MountStatus::Committed
            );
            assert_eq!(response(disk, 0x14, &[unit]), [0x38 | unit]);
            finish_swap(disk);
            assert_eq!(response(disk, 0x14, &[unit]), [0x78 | unit]);
            for opcode in [1, 0x11] {
                command(disk, opcode, &[1, unit, 0, 1]);
                for _ in 0..256 {
                    put(disk, 0xee);
                }
                assert_eq!(status(disk), 0x81);
            }
            command(disk, 2, &[1, unit, 0, 1]);
            assert_eq!(response(disk, 3, &[]), [0x55; 256]);
            assert_eq!(
                disk.media().container(protected.container).unwrap().bytes(),
                before
            );
            command(disk, 2, &[1, unit, 0, 2]);
            assert_eq!(status(disk), 0x81);
            assert!(response(disk, 3, &[]).is_empty());
            assert_eq!(disk.request_mount(unit + 1, None), MountStatus::Committed);
            assert_eq!(response(disk, 0x23, &[unit]), [0xff]);
            command(disk, 2, &[1, unit, 0, 1]);
            assert_eq!(status(disk), 0x81);
            assert!(response(disk, 0x12, &[]).is_empty());
        }
        assert_eq!(response(disk, 7, &[]), [0]);
        command(disk, 0x10, &[]);
        assert_eq!(status(disk), 0x81);
        assert!(response(disk, 3, &[]).is_empty());
    }
}

#[test]
fn legacy_missing_boot_sector_and_unknown_command_leave_media_unchanged() {
    let mut machine = machine(vec![], false, MachineProfile::default());
    let mut bytes = single_sector_d88(0x44, false);
    bytes[0x2b2] = 2;
    let container = machine
        .media_mut()
        .add(D88Container::parse(bytes.clone()).unwrap());
    assert_eq!(
        machine.request_mount(
            1,
            Some(ImageRef {
                container,
                image_index: 0
            })
        ),
        MountStatus::Committed
    );
    assert!(machine.pending_main_irq().is_none());
    command(&mut machine, 0xfe, &[]);
    assert_eq!(machine.pending_main_irq(), Some(Source::Expansion3));
    assert!(get(&mut machine).is_none());
    assert_eq!(status(&mut machine), 0x80);
    assert!(response(&mut machine, 3, &[]).is_empty());
    command(&mut machine, 0x10, &[]);
    assert_eq!(status(&mut machine), 0x81);
    assert!(response(&mut machine, 0x12, &[]).is_empty());
    assert_eq!(machine.media().container(container).unwrap().bytes(), bytes);
}

fn fdc_read(machine: &mut Machine<DiskMedia>, unit: u8) {
    for byte in [0x46, unit, 0, 0, 1, 1, 1, 0x1b, 0xff] {
        machine.write_sub_port(0xfb, byte);
    }
}

#[test]
fn disk_rom_reads_restart_non_dma_pacing_at_the_input_instruction_boundary() {
    for main_cpu_clock in [CpuClock::Mhz4, CpuClock::Mhz8] {
        let profile = MachineProfile {
            main_cpu_clock,
            ..MachineProfile::default()
        };
        let mut machine = machine(vec![0xdb, 0xfb, 0x76], false, profile);
        for byte in [0x03, 0xff, 1] {
            machine.write_sub_port(0xfb, byte);
        }
        fdc_read(&mut machine, 0);
        machine.step_cpu(Cpu::Sub, |_| {}).unwrap();
        assert_eq!(machine.sub_cpu().unwrap().registers.af >> 8, 0x11);
        assert_eq!(machine.tick(), GuestTick::new(22));
        machine.run_until(GuestTick::new(255), |_| {}).unwrap();
        assert!(!machine.sub_irq());
        machine.run_until(GuestTick::new(256), |_| {}).unwrap();
        assert!(machine.sub_irq());
    }
}

fn finish_fdc_read(machine: &mut Machine<DiskMedia>) {
    machine.read_sub_port(0xf8);
    assert!(machine.sub_irq());
    let result: [u8; 7] = std::array::from_fn(|_| machine.read_sub_port(0xfb));
    assert_eq!(&result[1..3], [0, 0]);
}

#[test]
fn fdc_keeps_the_old_sector_through_access_and_swaps_only_the_selected_drive() {
    let mut machine = machine(halt_rom(), false, MachineProfile::default());
    assert_eq!(machine.disk_route(), DiskRoute::SubCpu);
    fdc_read(&mut machine, 0);
    assert_eq!(machine.read_sub_port(0xfb), 0x11);
    let other = machine.media().mounted(2);
    let replacement = add_disk(machine.media_mut(), 0x33, false);
    assert_eq!(
        machine.request_mount(1, Some(replacement)),
        MountStatus::Pending
    );
    assert_eq!(machine.request_mount(1, None), MountStatus::Busy);
    assert_ne!(
        machine.media().mounted(1).unwrap().container,
        replacement.container
    );
    machine.run_until(GuestTick::new(256), |_| {}).unwrap();
    assert_eq!(machine.read_sub_port(0xfb), 0x11);
    finish_fdc_read(&mut machine);
    assert_eq!(
        machine.media().mounted(1).unwrap().container,
        replacement.container
    );
    assert_eq!(machine.media().mounted(2), other);
    finish_swap(&mut machine);
    for (unit, marker) in [(0, 0x33), (1, 0x22)] {
        fdc_read(&mut machine, unit);
        assert_eq!(machine.read_sub_port(0xfb), marker);
        finish_fdc_read(&mut machine);
    }
}

fn sense_drive_status(machine: &mut Machine<DiskMedia>, unit: u8) -> u8 {
    machine.write_sub_port(0xfb, 0x04);
    machine.write_sub_port(0xfb, unit);
    machine.read_sub_port(0xfb)
}

#[test]
fn swapped_disk_reports_not_ready_until_it_is_inserted() {
    // Ready and two-side: D.C.コネクション waits for two-side to drop.
    const READY_TWO_SIDE: u8 = 0x28;
    let mut machine = machine(halt_rom(), false, MachineProfile::default());
    let replacement = add_disk(machine.media_mut(), 0x33, false);
    assert_eq!(
        sense_drive_status(&mut machine, 0) & READY_TWO_SIDE,
        READY_TWO_SIDE
    );
    assert_eq!(
        machine.request_mount(1, Some(replacement)),
        MountStatus::Committed
    );
    // The selection is visible at once; the guest sees an empty drive.
    assert_eq!(
        machine.media().mounted(1).unwrap().container,
        replacement.container
    );
    assert_eq!(sense_drive_status(&mut machine, 0) & READY_TWO_SIDE, 0);
    assert_eq!(
        sense_drive_status(&mut machine, 1) & READY_TWO_SIDE,
        READY_TWO_SIDE
    );

    let before = machine
        .tick()
        .checked_advance(SWAP_EMPTY_TICKS - 1000)
        .unwrap();
    machine.run_until(before, |_| {}).unwrap();
    assert_eq!(sense_drive_status(&mut machine, 0) & READY_TWO_SIDE, 0);
    finish_swap(&mut machine);
    assert_eq!(
        sense_drive_status(&mut machine, 0) & READY_TWO_SIDE,
        READY_TWO_SIDE
    );
    fdc_read(&mut machine, 0);
    assert_eq!(machine.read_sub_port(0xfb), 0x33);
}

#[test]
fn reset_inserts_a_swapped_disk_and_eject_cancels_it() {
    let profile = MachineProfile::default();
    let mut machine = machine(halt_rom(), false, profile);
    let replacement = add_disk(machine.media_mut(), 0x33, false);
    machine.request_mount(1, Some(replacement));
    machine.reset(profile, BasicMode::V2, false, None, true);
    assert_ne!(sense_drive_status(&mut machine, 0) & 0x20, 0);

    machine.request_mount(2, Some(replacement));
    assert_eq!(machine.request_mount(2, None), MountStatus::Committed);
    assert!(machine.media().mounted(2).is_none());
    finish_swap(&mut machine);
    assert_eq!(sense_drive_status(&mut machine, 1) & 0x20, 0);
}

fn disk_boot_rom() -> Vec<u8> {
    let mut rom = vec![0xf3];
    // READ DATA on drive 1, then save the first data byte in sub RAM.
    for byte in [0x46, 0, 0, 0, 1, 1, 1, 0x1b, 0xff] {
        rom.extend([0x3e, byte, 0xd3, 0xfb]);
    }
    rom.extend([0xdb, 0xfb, 0x32, 0x00, 0x40, 0xdb, 0xf8, 0x76]);
    rom
}

fn opna_extended(machine: &mut Machine<DiskMedia>, register: u8, value: u8) {
    machine.write_main_port(0x46, register);
    machine.write_main_port(0x47, value);
}

/// Stores four bytes at the start of the ADPCM RAM through the guest ports.
fn write_adpcm_ram(machine: &mut Machine<DiskMedia>, bytes: [u8; 4]) {
    opna_extended(machine, 0, 0x60);
    // Control, then start and stop address 0, then the highest limit.
    for register in 1..=5 {
        opna_extended(machine, register, 0);
    }
    for register in [12, 13] {
        opna_extended(machine, register, 0xff);
    }
    for value in bytes {
        opna_extended(machine, 8, value);
    }
    opna_extended(machine, 0, 0);
}

fn read_adpcm_ram(machine: &mut Machine<DiskMedia>) -> [u8; 4] {
    opna_extended(machine, 0, 0x20);
    machine.write_main_port(0x46, 8);
    // The first two reads only fill the chip's buffer.
    machine.read_main_port(0x47);
    machine.read_main_port(0x47);
    let bytes = std::array::from_fn(|_| machine.read_main_port(0x47));
    opna_extended(machine, 0, 0);
    bytes
}

#[test]
fn warm_reset_keeps_ram_and_cold_reset_reinitializes_it() {
    let profile = MachineProfile::default();
    let adpcm = [0x12, 0x34, 0x56, 0x78];
    for preserve_ram in [true, false] {
        let mut machine = machine(halt_rom(), true, profile);
        let n88 = machine.read_main_memory(0);
        let disk_rom = machine.read_sub_memory(0);
        let sub_pattern = machine.read_sub_memory(0x4029);
        let fresh_adpcm = read_adpcm_ram(&mut machine);
        machine.write_main_memory(0x9000, 0x35);
        machine.write_sub_memory(0x4029, !sub_pattern);
        write_adpcm_ram(&mut machine, adpcm);
        assert_eq!(read_adpcm_ram(&mut machine), adpcm);
        machine.set_key(pc88_machine::Key::new(3, 5).unwrap(), true);
        let replacement_roms = (!preserve_ram).then(|| RomSet {
            n88: halt_rom(),
            disk_rom: halt_rom(),
            ..RomSet::default()
        });
        machine.reset(profile, BasicMode::V2, true, replacement_roms, preserve_ram);
        assert_eq!(machine.read_main_memory(0x9000) == 0x35, preserve_ram);
        let expected_adpcm = if preserve_ram { adpcm } else { fresh_adpcm };
        assert_eq!(read_adpcm_ram(&mut machine), expected_adpcm);
        // Both resets return the sub-system's RAM to its pattern.
        assert_eq!(machine.read_sub_memory(0x4029), sub_pattern);
        assert_eq!(machine.read_main_memory(0), n88);
        assert_eq!(machine.read_sub_memory(0), disk_rom);
        assert_eq!(machine.read_main_port(3), 0xff);
        assert!(machine.media().mounted(1).is_some());
    }
}

#[test]
fn rom_and_disk_boot_inputs_match_between_whole_and_split_execution() {
    let goal = GuestTick::new(150_000);
    for clock in [CpuClock::Mhz4, CpuClock::Mhz8] {
        for rom_boot in [false, true] {
            let profile = MachineProfile {
                main_cpu_clock: clock,
                ..MachineProfile::default()
            };
            let rom = if rom_boot {
                halt_rom()
            } else {
                disk_boot_rom()
            };
            let mut whole = machine(rom.clone(), rom_boot, profile);
            let mut split = machine(rom, rom_boot, profile);
            for machine in [&mut whole, &mut split] {
                assert_eq!(machine.read_main_port(0x40) & 8 != 0, rom_boot);
                machine.write_main_port(0x40, 0x80);
                machine.write_main_port(0x5c, 0);
                machine.write_main_memory(0xc000, 0x80);
            }
            let mut pcm_whole = Vec::new();
            let mut pcm_split = Vec::new();
            whole
                .run_until(goal, |frame| pcm_whole.push(frame))
                .unwrap();
            for tick in [13, 382, 1025, 128_799, 144_255, goal.value()] {
                split
                    .run_until(GuestTick::new(tick), |frame| pcm_split.push(frame))
                    .unwrap();
            }
            assert_eq!(whole.main_cpu().registers, split.main_cpu().registers);
            assert_eq!(
                whole.sub_cpu().unwrap().registers,
                split.sub_cpu().unwrap().registers
            );
            assert_eq!(
                whole.sub_cpu().unwrap().t_states(),
                split.sub_cpu().unwrap().t_states()
            );
            assert_eq!(whole.latest_frame(), split.latest_frame());
            assert_eq!(whole.latest_frame().unwrap().pixels[0], 0x00_00_ff);
            assert_eq!(pcm_whole, pcm_split);
            assert!(!pcm_whole.is_empty());
            if !rom_boot {
                assert_eq!(whole.read_sub_memory(0x4000), 0x11);
                assert_eq!(split.read_sub_memory(0x4000), 0x11);
            }
        }
    }
}
