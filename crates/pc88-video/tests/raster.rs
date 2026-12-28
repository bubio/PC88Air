use pc88_video::{Plane, RasterMode, Video};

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
