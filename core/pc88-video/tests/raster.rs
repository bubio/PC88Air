use pc88_video::{PLANE_SIZE, Plane, RasterMode, Rgb, Video};

const PLANES: [Plane; 3] = [Plane::Blue, Plane::Red, Plane::Green];

fn write_all(video: &mut Video, offset: usize, values: [u8; 3]) {
    for (plane, value) in PLANES.into_iter().zip(values) {
        assert!(video.write_plane(plane, offset, value));
    }
}

fn read_all(video: &Video, offset: usize) -> [u8; 3] {
    PLANES.map(|plane| video.read_plane(plane, offset).unwrap())
}

#[test]
fn scanline_snapshot_keeps_its_palette_across_a_raster_write() {
    let mut video = Video::default();
    let mode = RasterMode::Color200 { plane_mask: 7 };
    video.write_plane(Plane::Blue, 0, 0x80);
    video.write_plane(Plane::Blue, 80, 0x80);
    let before = video.raster_line(0, mode).unwrap();
    video.write_palette(1, 2, false);
    let after = video.raster_line(1, mode).unwrap();
    assert_eq!(before.graphics[0], 1);
    assert_eq!(after.graphics[0], 1);
    assert_eq!(before.palette[1].channels(), [0, 0, 255]);
    assert_eq!(after.palette[1].channels(), [255, 0, 0]);
}

#[test]
fn raster_expands_planes_in_msb_order_for_all_color_and_mono_masks() {
    let mut video = Video::default();
    for offset in 0..320 {
        let byte = offset as u8;
        video.write_plane(Plane::Blue, offset, byte);
        video.write_plane(Plane::Red, offset, byte.rotate_left(1));
        video.write_plane(Plane::Green, offset, !byte);
    }
    for row in 0..4 {
        for plane_mask in 0..8 {
            let colors = video
                .raster_line(row, RasterMode::Color200 { plane_mask })
                .unwrap();
            let mono = video
                .raster_line(row, RasterMode::Mono200 { plane_mask })
                .unwrap();
            for pixel in 0..640 {
                let byte = (row * 80 + pixel / 8) as u8;
                let shift = 7 - pixel % 8;
                let color = (((byte >> shift) & 1)
                    | (((byte.rotate_left(1) >> shift) & 1) << 1)
                    | (((!byte >> shift) & 1) << 2))
                    & plane_mask;
                assert_eq!(colors.graphics[pixel], color);
                assert_eq!(mono.graphics[pixel], u8::from(color != 0));
            }
        }
    }
}

#[test]
fn aliased_latches_and_per_plane_alu_operations_produce_the_expected_bits() {
    let mut video = Video::default();
    video.write_alu(0, 0x80, 0x41, 0);
    assert_eq!(video.read_alu(0, 5), Some(0x80));
    video.write_alu(1, 0, 0, 0x30);
    assert_eq!(video.read_plane(Plane::Red, 1), Some(0x80));
    assert_eq!(video.read_plane(Plane::Blue, 1), Some(0));
}

#[test]
fn analog_background_is_independent_and_mono_400_selects_the_second_plane() {
    let mut video = Video::default();
    video.write_palette(0, 0xb8, true);
    video.write_palette(0, 0xc7, true);
    video.write_plane(Plane::Red, 0, 0x01);
    let row = video.raster_line(200, RasterMode::Mono400).unwrap();
    assert_eq!(row.graphics[7], 1);
    assert_eq!(row.background.channels(), [255, 255, 0]);
    assert_eq!(row.palette[0].channels(), [0, 0, 0]);
    assert!(video.raster_line(400, RasterMode::Mono400).is_none());
}

#[test]
fn every_kind_of_write_marks_its_row_as_changed() {
    let mut video = Video::default();
    assert!(video.row_changed(199));
    let writes: [fn(&mut Video, usize); 3] = [
        |video, at| assert!(video.write_plane(Plane::Green, at, 0)),
        |video, at| assert!(video.write_alu(at, 0xff, 0, 0)),
        |video, at| assert!(video.write_alu(at, 0, 0, 0x10)),
    ];
    for write in writes {
        for row in [0, 1, 99, 199] {
            for column in [0, 79] {
                video.clear_changes();
                assert!((0..200).all(|row| !video.row_changed(row)));
                write(&mut video, row * 80 + column);
                assert!(video.row_changed(row));
            }
        }
    }
}

#[test]
fn each_plane_takes_its_own_alu_operation() {
    const BEFORE: u8 = 0b0011_1100;
    const VALUE: u8 = 0b0000_1111;
    // Bits n and n+4 of port 34h pick plane n's operation.
    let operations = [
        (0x00, BEFORE & !VALUE),
        (0x01, BEFORE | VALUE),
        (0x10, BEFORE ^ VALUE),
        (0x11, BEFORE),
    ];
    for (index, plane) in PLANES.into_iter().enumerate() {
        for (bits, expected) in operations {
            for (other_bits, other) in operations {
                let mut video = Video::default();
                write_all(&mut video, 7, [BEFORE; 3]);
                let others = (0..3).filter(|&other| other != index);
                let control = others.fold(bits << index, |all, other| all | other_bits << other);
                assert!(video.write_alu(7, VALUE, control, 0));
                for (at, value) in PLANES.into_iter().zip(read_all(&video, 7)) {
                    let wanted = if at == plane { expected } else { other };
                    assert_eq!(value, wanted, "control {control:02x} {at:?}");
                }
            }
        }
    }
}

#[test]
fn latched_writes_copy_all_planes_or_swap_blue_and_red() {
    for (control, expected) in [
        (0x10, [0x12, 0x34, 0x56]),
        (0x20, [0x34, 0xbb, 0xcc]),
        (0x30, [0xaa, 0x12, 0xcc]),
    ] {
        let mut video = Video::default();
        write_all(&mut video, 0, [0x12, 0x34, 0x56]);
        write_all(&mut video, 1, [0xaa, 0xbb, 0xcc]);
        video.read_alu(0, 0);
        assert!(video.write_alu(1, 0xff, 0, control));
        assert_eq!(read_all(&video, 1), expected, "control {control:02x}");
    }
}

#[test]
fn peeking_compares_like_a_read_but_leaves_the_latches() {
    let mut video = Video::default();
    write_all(&mut video, 0, [0x12, 0x34, 0x56]);
    write_all(
        &mut video,
        PLANE_SIZE - 1,
        [0b1111_0000, 0b1100_1100, 0b1010_1010],
    );
    video.read_alu(0, 0);
    for color in 0..8 {
        // The top bit of each byte is color 7 and the lowest is color 0.
        let expected = 1 << [0, 4, 2, 6, 1, 5, 3, 7][usize::from(color)];
        assert_eq!(video.peek_alu(PLANE_SIZE - 1, color), Some(expected));
    }
    video.write_alu(1, 0, 0, 0x10);
    assert_eq!(read_all(&video, 1), [0x12, 0x34, 0x56]);
    for color in 0..8 {
        let peeked = video.peek_alu(PLANE_SIZE - 1, color);
        assert_eq!(video.read_alu(PLANE_SIZE - 1, color), peeked);
    }
    assert_eq!(video.peek_alu(PLANE_SIZE, 0), None);
    assert_eq!(video.read_alu(PLANE_SIZE, 0), None);
    assert!(!video.write_alu(PLANE_SIZE, 0, 0, 0));
}

#[test]
fn analog_writes_fill_two_components_or_green_and_only_index_0_reaches_the_background() {
    let rgb = |red, green, blue| Rgb { red, green, blue };
    // Bits 7 and 6 aside, BAh is red 7, blue 2 and FDh is green 5.
    for (index, background) in [(0, false), (0, true), (1, false), (1, true), (7, true)] {
        let mut video = Video::default();
        video.write_palette(index, 4, false);
        let (mut palette, mut border) = video.colors();
        assert_eq!((palette[index], border), (rgb(0, 7, 0), Rgb::default()));

        let flag = if background { 0x80 } else { 0 };
        // The background has no green before the second write.
        for (value, change, first) in [
            (0x3a, rgb(7, 7, 2), rgb(7, 0, 2)),
            (0x7d, rgb(7, 5, 2), rgb(7, 5, 2)),
        ] {
            video.write_palette(index, value | flag, true);
            if index == 0 && background {
                border = first;
            } else {
                palette[index] = change;
            }
            assert_eq!(video.colors(), (palette, border), "{index} {value:02x}");
        }
    }
    let mut video = Video::default();
    let before = video.colors();
    video.write_palette(8, 7, true);
    assert_eq!(video.colors(), before);
}

#[test]
fn digital_writes_ignore_the_analog_flags() {
    let mut video = Video::default();
    video.write_palette(0, 0xc1, false);
    let blue = Rgb {
        blue: 7,
        ..Rgb::default()
    };
    assert_eq!(video.colors().0[0], blue);
    assert_eq!(video.colors().1, Rgb::default());
}

#[test]
fn each_mode_ends_after_its_own_last_line() {
    let video = Video::default();
    for (mode, lines) in [
        (RasterMode::Color200 { plane_mask: 7 }, 200),
        (RasterMode::Mono200 { plane_mask: 7 }, 200),
        (RasterMode::Mono400, 400),
    ] {
        assert!(video.raster_line(lines - 1, mode).is_some(), "{mode:?}");
        assert!(video.raster_line(lines, mode).is_none(), "{mode:?}");
    }
}

#[test]
fn plane_rows_expose_the_80_bytes_of_every_visible_row() {
    let mut video = Video::default();
    for row in [0, 1, 199] {
        let start = row * 80;
        write_all(&mut video, start, [1, 2, 3]);
        write_all(&mut video, start + 79, [4, 5, 6]);
        let planes = video.plane_row(row).unwrap();
        assert_eq!(planes.map(|bytes| bytes[0]), [1, 2, 3], "row {row}");
        assert_eq!(planes.map(|bytes| bytes[79]), [4, 5, 6], "row {row}");
    }
    assert!(video.plane_row(200).is_none());
}

#[test]
fn a_new_machine_takes_over_the_planes_but_not_the_colors() {
    let mut previous = Video::default();
    write_all(&mut previous, 5, [1, 2, 3]);
    previous.write_palette(1, 7, false);
    previous.clear_changes();
    let mut video = Video::default();
    video.clear_changes();
    video.preserve_planes_from(&mut previous);
    assert_eq!(read_all(&video, 5), [1, 2, 3]);
    assert_eq!(video.colors(), Video::default().colors());
    for row in 0..200 {
        assert!(video.row_changed(row) && previous.row_changed(row));
    }
}

#[test]
fn a_write_past_the_end_of_a_row_does_not_mark_it() {
    // Rows 7 and 8 meet where one 128-byte block of the change map ends.
    let mut video = Video::default();
    video.clear_changes();
    video.write_plane(Plane::Blue, 8 * 80, 1);
    assert!(!video.row_changed(7));
    assert!(video.row_changed(8));
}
