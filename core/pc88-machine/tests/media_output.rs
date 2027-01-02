use std::collections::HashSet;

use pc88_machine::{
    BasicMode, D88Container, DiskMedia, EmptyMedia, GuestTick, ImageRef, Machine, MachineProfile,
    Media, MediaError, Monitor, MountStatus, RomSet, SectorId, Track,
};

fn image(fill: u8) -> Vec<u8> {
    let header = 0x2b0usize;
    let length = header + 16 + 128;
    let mut bytes = vec![0; length];
    bytes[0x1c..0x20].copy_from_slice(&(length as u32).to_le_bytes());
    bytes[0x20..0x24].copy_from_slice(&(header as u32).to_le_bytes());
    bytes[header + 2] = 1;
    bytes[header + 4] = 1;
    bytes[header + 14] = 128;
    bytes[header + 16..].fill(fill);
    bytes
}

#[test]
fn two_mounts_share_writes_and_protection_without_affecting_other_images() {
    let untouched = image(0x99);
    let mut bytes = image(0x12);
    bytes.extend_from_slice(&untouched);
    let mut media = DiskMedia::default();
    let container = media.add(D88Container::parse(bytes).unwrap());
    let first = ImageRef {
        container,
        image_index: 0,
    };
    let second = ImageRef {
        container,
        image_index: 1,
    };
    assert!(media.set_mount(1, Some(first)));
    assert!(media.set_mount(2, Some(first)));
    let a = Track {
        unit: 0,
        cylinder: 0,
        head: 0,
    };
    let b = Track { unit: 1, ..a };
    media.write_sector(a, 0, &[0x23; 128], true).unwrap();
    let sector = media.sector(b, 0).unwrap();
    assert!(sector.deleted);
    assert_eq!(sector.bytes, &[0x23; 128]);
    assert!(media.set_protection(first, true));
    assert!(media.write_protected(1));
    assert_eq!(
        media.write_sector(b, 0, &[1; 128], false),
        Err(MediaError::WriteProtected)
    );
    assert_eq!(media.generation(first), Some(1));
    assert!(media.set_mount(2, Some(second)));
    assert!(!media.write_protected(1));
    assert!(media.set_protection(first, false));
    media
        .format_track(a, &[SectorId::from([4, 1, 7, 1])], 0xe5)
        .unwrap();
    let sector = media.sector(a, 0).unwrap();
    assert_eq!(sector.id, [4, 1, 7, 1].into());
    assert_eq!(sector.bytes, &[0xe5; 256]);
    assert_eq!(
        media.container(container).unwrap().image_bytes(1),
        Some(untouched.as_slice())
    );
    assert_eq!(media.generation(first), Some(2));
    assert_eq!(media.generation(second), Some(0));
}

#[test]
fn an_empty_medium_has_no_disk_and_rejects_changes() {
    let track = Track {
        unit: 0,
        cylinder: 0,
        head: 0,
    };
    let mut media = EmptyMedia;
    assert!(!media.needs_idle_notification());
    assert!(!media.ready(0) && !media.write_protected(0));
    assert_eq!(media.sector_count(track), 0);
    assert!(media.sector(track, 0).is_none());
    assert_eq!(
        media.write_sector(track, 0, &[0; 128], false),
        Err(MediaError::MissingSector)
    );
    assert_eq!(
        media.format_track(track, &[], 0),
        Err(MediaError::MissingSector)
    );
}

#[test]
fn tracks_are_found_by_cylinder_and_head() {
    // Only tracks 4 and 5 of the image, cylinder 2, have a sector.
    let mut bytes = image(0x12);
    let sector = bytes[0x2b0..].to_vec();
    let second = bytes.len() as u32;
    bytes.extend(sector);
    let size = bytes.len() as u32;
    bytes[0x1c..0x20].copy_from_slice(&size.to_le_bytes());
    bytes[0x20..0x24].fill(0);
    bytes[0x30..0x34].copy_from_slice(&0x2b0_u32.to_le_bytes());
    bytes[0x34..0x38].copy_from_slice(&second.to_le_bytes());
    let mut media = DiskMedia::default();
    let container = media.add(D88Container::parse(bytes).unwrap());
    let image = ImageRef {
        container,
        image_index: 0,
    };
    assert!(media.set_mount(1, Some(image)));
    for cylinder in 0..5 {
        for head in 0..3 {
            let track = Track {
                unit: 0,
                cylinder,
                head,
            };
            let found = cylinder == 2 && head < 2;
            assert_eq!(media.sector_count(track), usize::from(found));
            assert_eq!(media.sector(track, 0).is_some(), found);
        }
    }
}

fn disk_machine(images: usize) -> (Machine<DiskMedia>, Vec<ImageRef>) {
    let mut media = DiskMedia::default();
    let images = (0..images)
        .map(|index| ImageRef {
            container: media.add(D88Container::parse(image(index as u8)).unwrap()),
            image_index: 0,
        })
        .collect();
    let roms = RomSet {
        n88: vec![0xf3, 0x76],
        disk_rom: vec![0xf3, 0x76],
        ..RomSet::default()
    };
    let machine = Machine::new(MachineProfile::default(), BasicMode::V2, true, roms, media);
    (machine, images)
}

/// Makes drive 1 busy, so that a mount waits.
fn start_reading(machine: &mut Machine<DiskMedia>) {
    for byte in [0x46, 0, 0, 0, 1, 0, 1, 0x1b, 0x80] {
        machine.write_sub_port(0xfb, byte);
    }
    assert!(machine.drive_busy(0));
}

#[test]
fn mounts_reject_drives_and_images_that_do_not_exist() {
    let (mut machine, images) = disk_machine(1);
    let missing = ImageRef {
        image_index: 1,
        ..images[0]
    };
    assert!(machine.media().contains(images[0]) && !machine.media().contains(missing));
    for (drive, image) in [(0, images[0]), (3, images[0]), (1, missing)] {
        assert_eq!(
            machine.request_mount(drive, Some(image)),
            MountStatus::Invalid
        );
        assert!(!machine.media_mut().set_mount(drive, Some(image)));
    }
    // An empty drive takes a disk at once.
    assert_eq!(
        machine.request_mount(2, Some(images[0])),
        MountStatus::Committed
    );
    assert!(machine.media().ready(1) && !machine.media().ready(0));
}

#[test]
fn a_waiting_mount_can_be_canceled() {
    let (mut machine, images) = disk_machine(2);
    assert!(machine.media_mut().set_mount(1, Some(images[0])));
    assert!(!machine.media().needs_idle_notification());
    start_reading(&mut machine);
    assert!(!machine.cancel_mount(1) && !machine.mount_pending(1));
    assert_eq!(
        machine.request_mount(1, Some(images[1])),
        MountStatus::Pending
    );
    assert!(machine.media().needs_idle_notification());
    let pending = [0, 1, 2, 3].map(|drive| machine.mount_pending(drive));
    assert_eq!(pending, [false, true, false, false]);
    assert!(!machine.cancel_mount(0) && !machine.cancel_mount(2) && !machine.cancel_mount(3));
    assert!(machine.cancel_mount(1));
    assert!(!machine.mount_pending(1) && !machine.media().needs_idle_notification());
    machine.read_sub_port(0xf8);
    assert!(!machine.drive_busy(0));
    assert_eq!(
        machine.media().mounted(1).unwrap().container,
        images[0].container
    );
    // A replacement also needs notifications until it is in the drive.
    assert_eq!(
        machine.request_mount(1, Some(images[1])),
        MountStatus::Committed
    );
    assert!(machine.media().needs_idle_notification());
}

#[test]
fn compacting_keeps_every_disk_in_use_and_renumbers_the_rest() {
    let (mut machine, images) = disk_machine(7);
    let [_, held, waiting, _, inserting, kept, _] = images[..] else {
        unreachable!()
    };
    assert!(machine.media_mut().set_mount(1, Some(held)));
    assert!(machine.media_mut().set_mount(2, Some(held)));
    machine.request_mount(2, Some(inserting));
    start_reading(&mut machine);
    machine.request_mount(1, Some(waiting));
    let disposable: HashSet<_> = images
        .iter()
        .map(|image| image.container)
        .filter(|&container| container != kept.container)
        .collect();
    let fill = |machine: &Machine<DiskMedia>, container| {
        machine
            .media()
            .container(container)
            .and_then(|disk| disk.bytes().last().copied())
    };

    let ids = machine.media_mut().compact(&disposable);

    assert_eq!(ids.len(), 4);
    for (image, marker) in [(held, 1), (waiting, 2), (inserting, 4), (kept, 5)] {
        assert_eq!(fill(&machine, ids[&image.container]), Some(marker));
    }
    let mounted = [1, 2].map(|drive| machine.media().mounted(drive).unwrap().container);
    assert_eq!(mounted.map(|id| fill(&machine, id)), [Some(1), Some(4)]);
    machine.read_sub_port(0xf8);
    let next = machine.media().mounted(1).unwrap().container;
    assert_eq!(fill(&machine, next), Some(2));
}

#[test]
fn graphics_redrawn_after_scanout_use_the_palette_of_each_line() {
    let mut machine = Machine::new(
        MachineProfile::default(),
        BasicMode::V2,
        true,
        RomSet {
            n88: vec![0xf3, 0x76],
            ..RomSet::default()
        },
        EmptyMedia,
    );
    machine.write_main_port(0x5c, 0);
    for bit in [0x80, 0x40, 0x80] {
        machine.write_main_port(0x55, 1);
        machine.write_main_memory(0xc000, 0);
        let start = machine.tick();
        machine
            .run_until(start.checked_advance(322).unwrap(), |_| {})
            .unwrap();
        machine.write_main_port(0x55, 2);
        machine
            .run_until(start.checked_advance(2000).unwrap(), |_| {})
            .unwrap();
        machine.write_main_memory(0xc000, bit);
        machine.run_frames(1, |_| {}).unwrap();
        let pixels = &machine.latest_frame().unwrap().pixels;
        let x = usize::from(bit == 0x40);
        assert_eq!(pixels[x], 0x0000ff);
        assert_eq!(pixels[640 + x], 0xff0000);
        assert_eq!(pixels[1 - x], 0);
    }
}

#[test]
fn first_completed_frame_retains_each_scanlines_palette_and_pcm_time() {
    let mut machine = Machine::new(
        MachineProfile::default(),
        BasicMode::V2,
        true,
        RomSet {
            n88: vec![0xf3, 0x76],
            ..RomSet::default()
        },
        EmptyMedia,
    );
    machine.write_main_port(0x5c, 0);
    machine.write_main_memory(0xc000, 0x80);
    machine.run_until(GuestTick::new(322), |_| {}).unwrap();
    machine.write_main_port(0x55, 2);
    machine.write_main_port(0x40, 0x80);
    let mut reference = Vec::new();
    machine
        .run_frames(1, |sample| reference.push(sample))
        .unwrap();
    let frame = machine.latest_frame().unwrap();
    assert_eq!(frame.guest_tick, machine.tick());
    assert_eq!((frame.width, frame.height), (640, 400));
    assert_eq!(frame.pixels[0], 0x00_00_ff);
    assert_eq!(frame.pixels[640], 0xff_00_00);
    assert!(
        reference
            .iter()
            .all(|sample| sample.left != 0 && sample.left == sample.right)
    );
    let (frame, pcm) = machine.run_frame_output().unwrap();
    assert!(pcm.start_tick > reference.last().unwrap().tick && pcm.start_tick < frame.guest_tick);
    assert!((866..=868).contains(&pcm.samples.len()));
}

/// A program that rewrites analog palette 0 in a loop, so each scanline
/// shows the color of the moment it was drawn.
fn palette_sweep() -> Machine<EmptyMedia> {
    // LD A,20h; OUT (32h),A; LD B,0; loop: LD A,B; AND 3Fh; OUT (54h),A;
    // INC B; JR loop
    let n88 = vec![
        0x3e, 0x20, 0xd3, 0x32, 0x06, 0x00, 0x78, 0xe6, 0x3f, 0xd3, 0x54, 0x04, 0x18, 0xf8,
    ];
    Machine::new(
        MachineProfile::default(),
        BasicMode::V2,
        true,
        RomSet {
            n88,
            ..RomSet::default()
        },
        EmptyMedia,
    )
}

#[test]
fn a_multi_frame_run_ends_on_the_same_frame_as_single_frame_runs() {
    for start in [0, 50_000] {
        let mut whole = palette_sweep();
        let mut single = palette_sweep();
        for machine in [&mut whole, &mut single] {
            machine.run_until(GuestTick::new(start), |_| {}).unwrap();
        }
        let (mut whole_pcm, mut single_pcm) = (Vec::new(), Vec::new());
        whole
            .run_frames(5, |sample| whole_pcm.push(sample))
            .unwrap();
        for _ in 0..5 {
            single
                .run_frames(1, |sample| single_pcm.push(sample))
                .unwrap();
        }
        let frame = whole.latest_frame().unwrap();
        assert_eq!(frame, single.latest_frame().unwrap(), "start {start}");
        assert_eq!(whole_pcm, single_pcm);
        let mut colors = frame.pixels.clone();
        colors.sort_unstable();
        colors.dedup();
        assert!(colors.len() > 8, "the sweep changes colors between lines");
        // Later runs draw every line again.
        whole
            .run_until(whole.tick().checked_advance(10_000).unwrap(), |_| {})
            .unwrap();
        single
            .run_until(single.tick().checked_advance(10_000).unwrap(), |_| {})
            .unwrap();
        whole.run_frames(1, |_| {}).unwrap();
        single.run_frames(1, |_| {}).unwrap();
        assert_eq!(whole.latest_frame(), single.latest_frame());
    }
}

#[test]
fn color_graphics_dot_zero_shows_palette_zero_not_the_background() {
    let mut machine = Machine::new(
        MachineProfile::default(),
        BasicMode::V2,
        true,
        RomSet {
            n88: vec![0xf3, 0x76],
            ..RomSet::default()
        },
        EmptyMedia,
    );
    // 宇宙牧師 hides the digital-monitor text by setting palette 0 close to
    // the text's palette 2 in analog mode; port 0x52 stays black.
    for (port, value) in [(0x32, 0x20), (0x54, 0x3f), (0x54, 0x41)] {
        machine.write_main_port(port, value);
    }
    machine.run_frames(1, |_| {}).unwrap();
    assert_eq!(machine.latest_frame().unwrap().pixels[0], 0xff_24_ff);
}

#[test]
fn tall_text_cells_preserve_the_font_rows_and_blank_padding() {
    for (monitor, pitch) in [(Monitor::Khz24, 20), (Monitor::Khz15, 10)] {
        let mut font = vec![0; 2048];
        let glyph = usize::from(b'A') * 8;
        font[glyph] = 0x80;
        font[glyph + 7] = 0x80;
        let mut machine = Machine::new(
            MachineProfile {
                monitor,
                ..MachineProfile::default()
            },
            BasicMode::V2,
            true,
            RomSet {
                n88: vec![0xf3, 0x76],
                font,
                ..RomSet::default()
            },
            EmptyMedia,
        );
        machine.write_main_memory(0xf000, b'A');
        for (port, value) in [
            (0x30, 1),
            (0x51, 0),
            (0x50, 78),
            (0x50, 19),
            (0x50, pitch - 1),
            (0x50, 0x20),
            (0x50, 0x20),
            (0x64, 0),
            (0x64, 0xf0),
            (0x65, 1),
            (0x65, 0x80),
            (0x68, 4),
            (0x51, 0x20),
        ] {
            machine.write_main_port(port, value);
        }
        machine.run_frames(2, |_| {}).unwrap();
        let frame = machine.latest_frame().unwrap();
        let lit_rows: Vec<_> = (0..20)
            .filter(|y| frame.pixels[y * frame.width] != 0)
            .collect();
        assert_eq!(lit_rows, [0, 1, 14, 15], "{monitor:?}");
        assert_eq!(machine.text_glyph(0, usize::from(pitch - 1)), Some(0));
    }
}

#[test]
fn skip_line_shows_each_fetched_row_over_two_display_rows() {
    let mut font = vec![0; 2048];
    let glyph = usize::from(b'A') * 8;
    font[glyph] = 0x80;
    font[glyph + 7] = 0x80;
    let mut machine = Machine::new(
        MachineProfile::default(),
        BasicMode::V2,
        true,
        RomSet {
            n88: vec![0xf3, 0x76],
            font,
            ..RomSet::default()
        },
        EmptyMedia,
    );
    // Two fetched rows of 80 characters and one attribute pair each.
    let stride = 82;
    machine.write_main_memory(0xf000, b'A');
    machine.write_main_memory(0xf000 + 81, 0x04); // row 0: reverse
    machine.write_main_memory(0xf000 + stride, b'A');
    let count = (2 * stride - 1) as u8;
    for (port, value) in [
        (0x30, 1),
        (0x51, 0),
        (0x50, 78),
        (0x50, 3),
        (0x50, 0x80 | 15),
        (0x50, 0x20),
        (0x50, 0),
        (0x64, 0),
        (0x64, 0xf0),
        (0x65, count),
        (0x65, 0x80),
        (0x68, 4),
        (0x51, 0x20),
    ] {
        machine.write_main_port(port, value);
    }
    machine.run_frames(2, |_| {}).unwrap();
    let frame = machine.latest_frame().unwrap();
    let lit_rows: Vec<_> = (0..64)
        .filter(|y| frame.pixels[y * frame.width] != 0)
        .collect();
    // Row 0 is reversed: the glyph lines go dark and the blank second
    // display row stays filled, so the reverse masks both rows.
    let mut expected: Vec<_> = (2..14).chain(16..32).collect();
    // Row 1 starts at display row 2, not display row 1.
    expected.extend([32, 33, 46, 47]);
    assert_eq!(lit_rows, expected);
    assert_eq!(machine.text_glyph(0, 32), Some(0x80));
    assert_eq!(machine.text_glyph(0, 16), Some(0));
}

#[test]
fn recycled_scanlines_match_fresh_buffers_after_video_changes() {
    for monitor in [Monitor::Khz15, Monitor::Khz24] {
        let make = || {
            Machine::new(
                MachineProfile {
                    monitor,
                    ..MachineProfile::default()
                },
                BasicMode::V2,
                true,
                RomSet {
                    n88: vec![0xf3, 0x76],
                    ..RomSet::default()
                },
                EmptyMedia,
            )
        };
        let (mut recycled, mut fresh) = (make(), make());
        // Keep the reference frames alive so none of their pixels can be reused.
        let mut held = Vec::new();
        for frame in 0..16 {
            for machine in [&mut recycled, &mut fresh] {
                match frame {
                    0 => {
                        machine.write_main_port(0x5c, 0);
                        machine.write_main_memory(0xc000, 0x80);
                    }
                    3 => machine.write_main_memory(0xc000, 0x44),
                    6 => machine.write_main_port(0x55, 0x07),
                    9 => machine.write_main_port(0x31, 0x08),
                    12 => machine.write_main_port(0x31, 0x19),
                    _ => {}
                }
                machine
                    .run_frames(if frame == 10 { 3 } else { 1 }, |_| {})
                    .unwrap();
            }
            held.push(fresh.share_frame().unwrap());
            assert!(
                recycled.latest_frame() == fresh.latest_frame(),
                "{monitor:?} frame {frame}"
            );
        }
    }
}

#[test]
fn a_shared_frame_keeps_its_pixels_while_later_frames_are_drawn() {
    let mut machine = Machine::new(
        MachineProfile::default(),
        BasicMode::V2,
        true,
        RomSet {
            n88: vec![0xf3, 0x76],
            ..RomSet::default()
        },
        EmptyMedia,
    );
    machine.write_main_port(0x5c, 0);
    machine.write_main_memory(0xc000, 0x80);
    machine.run_frames(1, |_| {}).unwrap();
    let frame = machine.share_frame().unwrap();
    assert!(std::ptr::eq(&*frame, machine.latest_frame().unwrap()));

    machine.write_main_memory(0xc000, 0);
    machine.run_frames(3, |_| {}).unwrap();
    assert_eq!(machine.latest_frame().unwrap().pixels[0], 0);
    assert_eq!(frame.pixels[0], 0x00_00_ff);
}
