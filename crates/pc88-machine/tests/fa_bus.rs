use pc88_machine::{BasicMode, DiskMedia, DiskRoute, EmptyMedia, Machine, MachineProfile, RomSet};
use pc88_time::GuestTick;

#[test]
fn fa_rom_banks_and_text_window_use_contract_fill_values() {
    let mut roms = RomSet {
        n88: vec![0xf3],
        ..RomSet::default()
    };
    roms.extensions[2] = vec![0x76];
    let mut machine = Machine::new(
        MachineProfile::default(),
        BasicMode::V2,
        true,
        roms,
        EmptyMedia,
    );
    assert_eq!(machine.read_main_memory(0), 0xf3);
    assert_eq!(machine.read_main_memory(1), 0xff);
    machine.write_main_port(0x71, 0xfe);
    assert_eq!(machine.read_main_memory(0x6000), 0);
    machine.write_main_port(0x32, 2);
    assert_eq!(machine.read_main_memory(0x6000), 0x76);
    assert_eq!(machine.read_main_memory(0x6001), 0);
    machine.write_main_port(0x70, 0x90);
    machine.write_main_memory(0x8001, 0xa5);
    assert_eq!(machine.read_main_memory(0x9001), 0xa5);
    machine.write_main_port(0x31, 4);
    assert_eq!(machine.read_main_memory(0), 0xff);
}

#[test]
fn sub_rom_is_read_only_and_mirrored() {
    let roms = RomSet {
        disk_rom: vec![0xf3],
        ..RomSet::default()
    };
    let mut machine = Machine::new(
        MachineProfile::default(),
        BasicMode::V2,
        true,
        roms,
        EmptyMedia,
    );
    assert_eq!(machine.disk_route(), DiskRoute::SubCpu);
    assert_eq!(machine.read_sub_memory(0x8000), 0xf3);
    assert_eq!(machine.read_sub_memory(0x8001), 0xfe);
    machine.write_sub_memory(0, 0);
    machine.write_sub_memory(0xc029, 0xa5);
    assert_eq!(machine.read_sub_memory(0), 0xf3);
    assert_eq!(machine.read_sub_memory(0x4029), 0xa5);
    assert_eq!(machine.read_sub_port(0xfa), 0x80);
}

#[test]
fn observing_mapped_alu_bytes_does_not_replace_the_hardware_latch() {
    let mut machine = Machine::new(
        MachineProfile::default(),
        BasicMode::V2,
        true,
        RomSet::default(),
        EmptyMedia,
    );
    machine.write_main_port(0x5c, 0);
    machine.write_main_memory(0xc000, 0xa5);
    machine.write_main_memory(0xc001, 0x5a);
    machine.write_main_port(0x32, 0x40);
    machine.write_main_port(0x35, 0x81);
    assert_eq!(machine.read_main_memory(0xc000), 0xa5);
    assert_eq!(machine.peek_main_memory(0xc001), 0x5a);
    machine.write_main_port(0x35, 0x91);
    machine.write_main_memory(0xc002, 0);
    machine.write_main_port(0x32, 0);
    machine.write_main_port(0x5c, 0);
    assert_eq!(machine.read_main_memory(0xc002), 0xa5);
}

#[test]
fn port_5c_reports_the_selected_bank_with_its_bit_set() {
    let mut machine = Machine::new(
        MachineProfile::default(),
        BasicMode::V2,
        true,
        RomSet::default(),
        EmptyMedia,
    );
    // Main RAM, then each GVRAM plane; a handler that saves this value and
    // writes it back must restore the same selection.
    assert_eq!(machine.read_main_port(0x5c), 0xf8);
    for (port, expected) in [(0x5c, 0xf9), (0x5d, 0xfa), (0x5e, 0xfc)] {
        machine.write_main_port(port, 0);
        assert_eq!(machine.read_main_port(0x5c), expected);
    }
    machine.write_main_port(0x5f, 0);
    assert_eq!(machine.read_main_port(0x5c), 0xf8);
}

#[test]
fn video_memory_wait_and_text_dma_feed_the_font_mapping() {
    let profile = MachineProfile {
        main_cpu_clock: pc88_machine::CpuClock::Mhz8,
        ..MachineProfile::default()
    };
    let mut font = vec![0; 2048];
    font[usize::from(b'A') * 8] = 0x81;
    let roms = RomSet {
        font,
        kanji: [vec![0x55, 0xaa], vec![]],
        ..RomSet::default()
    };
    let mut machine = Machine::new(profile, BasicMode::V2, true, roms, EmptyMedia);
    assert_eq!(machine.read_main_port(0xe8), 0xaa);
    assert_eq!(machine.read_main_port(0xe9), 0x55);
    machine.write_main_port(0xe8, 1);
    assert_eq!(machine.read_main_port(0xe8), 0xff);
    assert_eq!(
        machine.main_wait_tstates(pc88_z80::bus::BusCycle::OpcodeFetch(0)),
        1
    );
    machine.write_main_port(0x5c, 0);
    machine.write_main_memory(0xc000, 0x80);
    assert_eq!(machine.graphics_line(0).unwrap().graphics[0], 1);
    machine.write_main_port(0x5f, 0);
    machine.write_main_memory(0xf000, b'A');
    for (port, value) in [
        (0x64, 0),
        (0x64, 0xf0),
        (0x65, 1),
        (0x65, 0x80),
        (0x68, 4),
        (0x51, 0x20),
    ] {
        machine.write_main_port(port, value);
    }
    machine
        .advance_devices(GuestTick::new(134_000), |_| {})
        .unwrap();
    assert_eq!(machine.text_dma_bytes().first(), Some(&b'A'));
    assert_eq!(machine.text_glyph(0, 0), Some(0x81));
    assert!(machine.screen_text().starts_with("A\n"));
}

#[test]
fn fa_ports_route_keyboard_pio_pcm_and_disk_completion() {
    let mut machine = Machine::new(
        MachineProfile::default(),
        BasicMode::V2,
        true,
        RomSet::default(),
        EmptyMedia,
    );
    assert_eq!(machine.disk_route(), DiskRoute::Compatibility);
    let key = pc88_keyboard::Key::new(3, 5).unwrap();
    machine.set_key(key, true);
    assert_eq!(machine.read_main_port(0xcb03), 0xdf);
    machine.write_main_port(0xff, 0x99);
    machine.write_main_port(0xff, 0x0f);
    machine.write_main_port(0xfd, 0xfe);
    machine.write_main_port(0xff, 0x0e);
    assert_eq!(
        machine.pending_main_irq(),
        Some(pc88_irq::Source::Expansion3)
    );
    machine.write_main_port(0xff, 0x0f);
    machine.write_main_port(0xfd, 6);
    machine.write_main_port(0xff, 0x0b);
    assert_eq!(machine.read_main_port(0xfc), 0x80);
    machine.write_main_port(0x44, 7);
    machine.write_main_port(0x45, 0x3f);
    machine.write_main_port(0x44, 8);
    machine.write_main_port(0x45, 15);
    let mut pcm = Vec::new();
    machine
        .advance_devices(GuestTick::new(168), |s| pcm.push(s))
        .unwrap();
    assert_eq!((pcm[0].left, pcm[0].right), (8000, 8000));
}

#[test]
fn high_speed_text_ram_ends_with_the_power_on_pattern_the_ipl_checks() {
    let mut machine = Machine::new(
        MachineProfile::default(),
        BasicMode::V2,
        true,
        RomSet::default(),
        EmptyMedia,
    );
    machine.write_main_port(0x32, 0);
    let tail: Vec<u8> = (0xfff8..=0xffff)
        .map(|address| machine.read_main_memory(address))
        .collect();
    assert_eq!(tail, [0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0]);
}

fn machine_with_ext_ram(cards: u8) -> Machine<EmptyMedia> {
    let profile = MachineProfile {
        ext_ram_cards: cards,
        ..MachineProfile::default()
    };
    Machine::new(profile, BasicMode::V2, true, RomSet::default(), EmptyMedia)
}

#[test]
fn ext_ram_banks_hold_separate_data_over_0000_to_7fff() {
    let mut machine = machine_with_ext_ram(1);
    machine.write_main_port(0xe2, 0x10);
    machine.write_main_memory(0x1234, 0xaa);
    machine.write_main_port(0xe3, 1);
    machine.write_main_memory(0x1234, 0xbb);
    // Writes alone leave reads on ROM; reads alone leave main RAM untouched.
    assert_eq!(machine.read_main_memory(0x1234), 0xff);
    machine.write_main_port(0xe2, 0x01);
    assert_eq!(machine.read_main_memory(0x1234), 0xbb);
    machine.write_main_port(0xe3, 0);
    assert_eq!(machine.read_main_memory(0x1234), 0xaa);
    // Bank 4 is not installed on one card: nothing is selected.
    machine.write_main_port(0xe3, 4);
    assert_eq!(machine.read_main_port(0xe3), 0xff);
    assert_eq!(machine.read_main_memory(0x1234), 0xff);
    machine.write_main_port(0xe2, 0);
    machine.write_main_port(0xe3, 0);
    assert_eq!(machine.read_main_port(0xe2), 0xee | 0x11);
}

#[test]
fn ext_ram_1mb_restores_the_read_back_of_banks_0_to_7() {
    let mut machine = machine_with_ext_ram(8);
    machine.write_main_port(0xe3, 0xf5);
    assert_eq!(machine.read_main_port(0xe3), 0xf5);
    machine.write_main_port(0xe3, 0x13);
    assert_eq!(machine.read_main_port(0xe3), 0x13);
    machine.write_main_port(0xe3, 0x08);
    assert_eq!(machine.read_main_port(0xe3), 0xff);
}

#[test]
fn no_ext_ram_leaves_ports_e2_e3_open() {
    let mut machine = machine_with_ext_ram(0);
    machine.write_main_port(0xe2, 0x11);
    machine.write_main_memory(0x10, 0x55);
    assert_eq!(machine.read_main_memory(0x10), 0xff);
}

#[test]
fn ext_ram_survives_a_ram_keeping_reset_unless_the_capacity_changes() {
    let fitted = |cards| MachineProfile {
        ext_ram_cards: cards,
        ..MachineProfile::default()
    };
    let mut machine = Machine::new(
        fitted(1),
        BasicMode::V2,
        true,
        RomSet::default(),
        DiskMedia::default(),
    );
    machine.write_main_port(0xe2, 0x11);
    machine.write_main_memory(0x4000, 0x5a);
    machine.reset(fitted(1), BasicMode::V2, true, None, true);
    // The ports return to their power-on state; the contents stay.
    assert_eq!(machine.read_main_port(0xe2), 0xff);
    machine.write_main_port(0xe2, 0x01);
    assert_eq!(machine.read_main_memory(0x4000), 0x5a);
    machine.reset(fitted(1), BasicMode::V2, true, None, false);
    machine.write_main_port(0xe2, 0x01);
    assert_eq!(machine.read_main_memory(0x4000), 0);
    machine.write_main_port(0xe2, 0x10);
    machine.write_main_memory(0x4000, 0x5a);
    machine.reset(fitted(8), BasicMode::V2, true, None, true);
    machine.write_main_port(0xe2, 0x01);
    assert_eq!(machine.read_main_memory(0x4000), 0);
}
