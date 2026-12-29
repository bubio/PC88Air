use pc88_d88::{D88Container, HEADER_SIZE, ParseError, UpdateError};

fn two_sectors(fill: u8, protected: bool) -> Vec<u8> {
    let size = HEADER_SIZE + 2 * (16 + 3);
    let mut file = vec![0; size];
    file[..4].copy_from_slice(b"demo");
    file[17] = 0x7c;
    file[0x1a] = if protected { 0x10 } else { 0 };
    file[0x1c..0x20].copy_from_slice(&(size as u32).to_le_bytes());
    file[0x20..0x24].copy_from_slice(&(HEADER_SIZE as u32).to_le_bytes());
    for (i, sector) in file[HEADER_SIZE..]
        .as_chunks_mut::<19>()
        .0
        .iter_mut()
        .enumerate()
    {
        sector[..6].copy_from_slice(&[12, 3, 9, 7, 2, 0]);
        sector[9..14].copy_from_slice(&[1, 3, 5, 7, 9]);
        sector[14..16].copy_from_slice(&3_u16.to_le_bytes());
        sector[16..].fill(fill + i as u8);
    }
    file
}

#[test]
fn updates_only_the_selected_payload_among_duplicate_ids_and_images() {
    let first = two_sectors(0xa0, false);
    let second = two_sectors(0xb0, false);
    let mut container = D88Container::parse([first.clone(), second.clone()].concat()).unwrap();
    assert_eq!(container.images().len(), 2);
    assert_eq!(container.images()[0].name_bytes(), b"demo");
    assert_eq!(container.images()[0].reserved_bytes[0], 0x7c);
    let sectors = container.images()[0].sectors(0).unwrap();
    assert_eq!(sectors[0].id, [12, 3, 9, 7]);
    assert_eq!(sectors[1].id, sectors[0].id);
    assert_eq!(sectors[1].reserved_bytes, [1, 3, 5, 7, 9]);
    container.replace_sector_data(0, 0, 1, &[0xff; 3]).unwrap();
    let mut expected = first;
    expected[HEADER_SIZE + 19 + 16..].fill(0xff);
    assert_eq!(container.image_bytes(0), Some(expected.as_slice()));
    assert_eq!(container.image_bytes(1), Some(second.as_slice()));
    assert_eq!(container.sector_data(0, 0, 0), Some([0xa0; 3].as_slice()));
}

#[test]
fn offset_past_the_image_cannot_read_into_a_following_image() {
    let mut first = two_sectors(0xa0, false);
    let bad_track = (first.len() + HEADER_SIZE) as u32;
    first[0x20..0x24].copy_from_slice(&bad_track.to_le_bytes());
    let second = two_sectors(0xb0, false);
    let parsed = D88Container::parse([first, second.clone()].concat()).unwrap();
    assert!(parsed.images()[0].sectors(0).unwrap().is_empty());
    assert_eq!(parsed.images()[0].track_offsets[0], 0);
    assert_eq!(parsed.image_bytes(1), Some(second.as_slice()));
}

#[test]
fn offset_inside_the_header_is_rejected() {
    let mut data = two_sectors(0xa0, false);
    data[0x24..0x28].copy_from_slice(&0x40_u32.to_le_bytes());
    assert_eq!(
        D88Container::parse(data).unwrap_err(),
        ParseError::TrackOffset { image: 0, track: 1 }
    );
}

/// Some 2D dumps continue the table past track 79 with offsets at and beyond
/// the image end; those tracks are unformatted and stay so after a format.
#[test]
fn trailing_offsets_at_or_past_the_end_are_unformatted() {
    let mut data = two_sectors(0xa0, false);
    let end = data.len() as u32;
    for (track, offset) in [(80, end), (81, end + 4352), (82, end + 8704)] {
        data[0x20 + track * 4..0x24 + track * 4].copy_from_slice(&offset.to_le_bytes());
    }
    let mut parsed = D88Container::parse(data).unwrap();
    assert_eq!(parsed.sector_data(0, 0, 1), Some(&[0xa1; 3][..]));
    assert!(parsed.images()[0].sectors(80).unwrap().is_empty());
    assert_eq!(parsed.images()[0].track_offsets[81], 0);
    parsed.format_track(0, 80, &[[40, 0, 1, 5]], 0xe5).unwrap();
    let image = &parsed.images()[0];
    assert_eq!(image.track_offsets[80], end);
    assert_eq!(image.track_offsets[81], 0);
    assert_eq!(image.track_offsets[82], 0);
    assert_eq!(parsed.sector_data(0, 80, 0), Some(&[0xe5; 4096][..]));
    assert_eq!(parsed.sector_data(0, 0, 0), Some(&[0xa0; 3][..]));
}

#[test]
fn bytes_too_short_for_a_sector_header_end_the_track() {
    let mut data = two_sectors(0xa0, false);
    // Junk shorter than a sector header after the last sector, as at the end
    // of exective.d88's first image.
    // A zero sector count makes the parser read on to the end of the track.
    data[HEADER_SIZE + 4] = 0;
    data[HEADER_SIZE + 19 + 4] = 0;
    data.extend([0xe5; 15]);
    let size = data.len() as u32;
    data[0x1c..0x20].copy_from_slice(&size.to_le_bytes());
    let parsed = D88Container::parse(data).unwrap();
    assert_eq!(parsed.sector_data(0, 0, 1), Some(&[0xa1; 3][..]));
    assert_eq!(parsed.sector_data(0, 0, 2), None);
}

#[test]
fn a_payload_past_the_end_of_the_file_ends_the_track() {
    let mut data = two_sectors(0xa0, false);
    data[HEADER_SIZE + 19 + 14] = 4;
    let parsed = D88Container::parse(data).unwrap();
    assert_eq!(parsed.sector_data(0, 0, 0), Some(&[0xa0; 3][..]));
    assert_eq!(parsed.images()[0].sectors(0).unwrap().len(), 1);
}

/// Splits the two sectors into tracks 0 and 1, with the payload of track 0
/// running over all of track 1.
fn overrunning_track() -> Vec<u8> {
    let mut data = two_sectors(0xa0, false);
    let track1 = (HEADER_SIZE + 19) as u32;
    data[0x24..0x28].copy_from_slice(&track1.to_le_bytes());
    data[HEADER_SIZE + 4] = 0;
    data[HEADER_SIZE + 14..HEADER_SIZE + 16].copy_from_slice(&22_u16.to_le_bytes());
    data
}

#[test]
fn a_payload_may_run_into_the_next_track() {
    let parsed = D88Container::parse(overrunning_track()).unwrap();
    let overrun = parsed.sector_data(0, 0, 0).unwrap();
    assert_eq!(overrun.len(), 22);
    assert_eq!(overrun[19..], [0xa1; 3]);
    assert_eq!(parsed.sector_data(0, 1, 0), Some(&[0xa1; 3][..]));
}

#[test]
fn a_payload_running_into_the_next_track_is_not_written_in_place() {
    let original = overrunning_track();
    let mut parsed = D88Container::parse(original.clone()).unwrap();
    assert_eq!(
        parsed.replace_sector_data(0, 0, 0, &[1; 22]),
        Err(UpdateError::InvalidTrack)
    );
    assert_eq!(parsed.bytes(), original);
}

#[test]
fn formatting_an_overrunning_track_keeps_the_next_track() {
    let mut parsed = D88Container::parse(overrunning_track()).unwrap();
    parsed.format_track(0, 0, &[[0, 0, 1, 0]], 0xe5).unwrap();
    assert_eq!(parsed.sector_data(0, 0, 0), Some(&[0xe5; 128][..]));
    assert_eq!(parsed.sector_data(0, 1, 0), Some(&[0xa1; 3][..]));
}

#[test]
fn trailing_bytes_after_valid_images_are_ignored_and_kept() {
    // ザナドゥSR.d88 has text after its five images whose "size" field is huge.
    let mut data = two_sectors(0xa0, false);
    data.extend(two_sectors(0xb0, false));
    let mut trailer = vec![0xff; 0x2b0];
    trailer[..7].copy_from_slice(b"00-Food");
    data.extend(&trailer);

    let parsed = D88Container::parse(data.clone()).unwrap();

    assert_eq!(parsed.images().len(), 2);
    assert_eq!(parsed.sector_data(1, 0, 0), Some(&[0xb0; 3][..]));
    assert_eq!(parsed.bytes(), &data[..]);
}

#[test]
fn a_short_trailer_after_a_valid_image_is_ignored() {
    let mut data = two_sectors(0xa0, false);
    data.extend([0; 5]);
    assert_eq!(D88Container::parse(data).unwrap().images().len(), 1);
}

#[test]
fn an_image_size_past_the_end_of_the_file_is_rejected() {
    let mut data = two_sectors(0xa0, false);
    data.truncate(data.len() - 1);
    assert!(matches!(
        D88Container::parse(data),
        Err(ParseError::ImageSize { image: 0, .. })
    ));
}

#[test]
fn failed_updates_leave_the_container_exactly_as_read() {
    let original = two_sectors(0xa0, true);
    let mut protected = D88Container::parse(original.clone()).unwrap();
    assert_eq!(
        protected.replace_sector_data(0, 0, 0, &[1; 3]),
        Err(UpdateError::WriteProtected)
    );
    assert_eq!(protected.bytes(), original);
    let original = two_sectors(0xa0, false);
    let mut writable = D88Container::parse(original.clone()).unwrap();
    assert_eq!(
        writable.replace_sector_data(0, 0, 0, &[1; 4]),
        Err(UpdateError::WrongLength {
            expected: 3,
            actual: 4
        })
    );
    assert_eq!(writable.bytes(), original);
}

#[test]
fn a_160_entry_track_table_preserves_the_following_image_on_format() {
    let short_header = 0x2a0;
    let mut first = two_sectors(0xa0, false);
    first.drain(short_header..HEADER_SIZE);
    let size = first.len() as u32;
    first[0x1c..0x20].copy_from_slice(&size.to_le_bytes());
    first[0x20..0x24].copy_from_slice(&0x2a0_u32.to_le_bytes());
    let second = two_sectors(0xb0, false);
    let mut parsed = D88Container::parse([first, second.clone()].concat()).unwrap();
    assert_eq!(parsed.sector_data(0, 0, 1), Some(&[0xa1; 3][..]));
    assert_eq!(
        parsed.format_track(0, 160, &[[80, 0, 1, 0]], 0xe5),
        Err(UpdateError::InvalidTrack)
    );
    parsed.format_track(0, 0, &[[0, 0, 1, 0]], 0xe5).unwrap();
    assert_eq!(parsed.images()[0].track_offsets[0], 0x2a0);
    assert_eq!(parsed.sector_data(0, 0, 0), Some(&[0xe5; 128][..]));
    assert_eq!(parsed.image_bytes(1), Some(second.as_slice()));
}

/// An image with no tracks whose size is exactly its header's.
fn header_only(size: usize) -> Vec<u8> {
    let mut file = vec![0; size];
    file[0x1c..0x20].copy_from_slice(&(size as u32).to_le_bytes());
    file
}

#[test]
fn an_image_may_consist_of_either_header_alone() {
    for (size, tracks) in [(0x2a0, 160), (HEADER_SIZE, 164)] {
        let parsed = D88Container::parse(header_only(size)).unwrap();
        let image = &parsed.images()[0];
        assert!(image.sectors(tracks - 1).unwrap().is_empty(), "{size:x}");
        assert!(image.sectors(tracks).is_none(), "{size:x}");
    }
    for size in [0x29f, 0x2a1, HEADER_SIZE - 1] {
        assert_eq!(
            D88Container::parse(header_only(size)).unwrap_err(),
            ParseError::ImageHeader { image: 0 },
            "{size:x}"
        );
    }
}

#[test]
fn a_track_at_2a0h_anywhere_in_the_table_means_160_entries() {
    for track in [0, 20, 159] {
        let mut data = two_sectors(0xa0, false);
        data.drain(0x2a0..HEADER_SIZE);
        let size = data.len() as u32;
        data[0x1c..0x20].copy_from_slice(&size.to_le_bytes());
        data[0x20..0x24].fill(0);
        data[0x20 + track * 4..0x24 + track * 4].copy_from_slice(&0x2a0_u32.to_le_bytes());
        let parsed = D88Container::parse(data).unwrap();
        assert_eq!(parsed.sector_data(0, track, 1), Some(&[0xa1; 3][..]));
        assert!(parsed.images()[0].sectors(160).is_none());
    }
}

#[test]
fn the_nine_reserved_header_bytes_are_kept() {
    let mut data = two_sectors(0xa0, false);
    data[17..26].copy_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8, 9]);
    let parsed = D88Container::parse(data).unwrap();
    assert_eq!(
        parsed.images()[0].reserved_bytes,
        [1, 2, 3, 4, 5, 6, 7, 8, 9]
    );
}

#[test]
fn parse_errors_name_the_image_and_what_is_wrong_with_it() {
    let mut oversized = two_sectors(0xa0, false);
    oversized[0x1c..0x20].copy_from_slice(&9999_u32.to_le_bytes());
    let mut bad_track = two_sectors(0xa0, false);
    bad_track[0x24..0x28].copy_from_slice(&0x40_u32.to_le_bytes());
    for (data, message) in [
        (vec![], "missing D88 header for image 0"),
        (oversized, "invalid D88 image 0 size: 9999 bytes"),
        (bad_track, "invalid track 1 offset in D88 image 0"),
    ] {
        assert_eq!(D88Container::parse(data).unwrap_err().to_string(), message);
    }
}

#[test]
fn a_write_can_set_the_data_mark_and_then_clears_the_recorded_error() {
    let mut original = two_sectors(0xa0, false);
    let header = HEADER_SIZE + 19;
    original[header + 7..header + 9].copy_from_slice(&[0x55, 0xb0]);
    for (deleted, mark, status) in [
        (None, 0x55, 0xb0),
        (Some(true), 0x10, 0),
        (Some(false), 0, 0),
    ] {
        let mut container = D88Container::parse(original.clone()).unwrap();
        container
            .write_sector(0, 0, 1, &[1, 2, 3], deleted)
            .unwrap();
        let mut expected = original.clone();
        expected[header + 7..header + 9].copy_from_slice(&[mark, status]);
        expected[header + 16..].copy_from_slice(&[1, 2, 3]);
        assert_eq!(container.bytes(), expected, "{deleted:?}");
        let sector = &container.images()[0].sectors(0).unwrap()[1];
        assert_eq!((sector.deleted_mark, sector.status), (mark, status));
    }
}

#[test]
fn formatting_writes_every_sector_header_inside_its_own_image() {
    let first = two_sectors(0xa0, false);
    let second = two_sectors(0xb0, false);
    let mut container = D88Container::parse([first.clone(), second.clone()].concat()).unwrap();
    let ids = [[1, 0, 2, 1], [1, 0, 1, 0]];
    container.format_track(1, 0, &ids, 0xe5).unwrap();

    let mut track = Vec::new();
    for (id, length) in [(ids[0], 256_u16), (ids[1], 128)] {
        track.extend(id);
        track.extend([2, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        track.extend(length.to_le_bytes());
        track.extend(vec![0xe5; usize::from(length)]);
    }
    let mut expected = second[..HEADER_SIZE].to_vec();
    expected.extend(track);
    let size = expected.len() as u32;
    expected[0x1c..0x20].copy_from_slice(&size.to_le_bytes());
    assert_eq!(container.image_bytes(0), Some(first.as_slice()));
    assert_eq!(container.image_bytes(1), Some(expected.as_slice()));
}

#[test]
fn a_format_rejects_a_track_without_sectors() {
    let original = two_sectors(0xa0, false);
    let mut container = D88Container::parse(original.clone()).unwrap();
    assert_eq!(
        container.format_track(0, 0, &[], 0xe5),
        Err(UpdateError::InvalidTrack)
    );
    assert_eq!(container.bytes(), original);
}

#[test]
fn a_format_counts_an_n_above_7_as_7() {
    let mut container = D88Container::parse(two_sectors(0xa0, false)).unwrap();
    let ids = [[0, 0, 1, 7], [0, 0, 2, 8], [0, 0, 3, 0xf7]];
    container.format_track(0, 0, &ids, 0xe5).unwrap();
    for (slot, id) in ids.iter().enumerate() {
        assert_eq!(container.images()[0].sectors(0).unwrap()[slot].id, *id);
        assert_eq!(container.sector_data(0, 0, slot), Some(&[0xe5; 16384][..]));
    }
}

/// Track 0 holds an ID without data between two sectors, track 1 one sector.
/// A second image follows.
fn missing_data_field(n: u8) -> Vec<u8> {
    let mut data = vec![0; HEADER_SIZE];
    data[0x20..0x24].copy_from_slice(&(HEADER_SIZE as u32).to_le_bytes());
    let mut sector = |id: [u8; 4], count: u8, status: u8, bytes: &[u8]| {
        data.extend(id);
        data.extend([count, 0, 0, 0x10, status, 1, 2, 3, 4, 5]);
        data.extend((bytes.len() as u16).to_le_bytes());
        data.extend(bytes);
        data.len() as u32
    };
    sector([0, 0, 1, 0], 3, 0, &[0x11; 128]);
    sector([0, 0, 2, n], 3, 0xf0, &[]);
    let next = sector([0, 0, 3, 0], 3, 0, &[0x33; 128]);
    let size = sector([0, 1, 1, 0], 1, 0, &[0x44; 128]);
    data[0x24..0x28].copy_from_slice(&next.to_le_bytes());
    data[0x1c..0x20].copy_from_slice(&size.to_le_bytes());
    data.extend(two_sectors(0xb0, false));
    data
}

#[test]
fn a_write_gives_a_sector_without_data_the_size_of_its_n() {
    for (n, size) in [(0, 128), (3, 1024), (7, 16384), (0xf7, 16384)] {
        let original = missing_data_field(n);
        let mut container = D88Container::parse(original).unwrap();
        let written: Vec<u8> = (0..size).map(|index| index as u8).collect();
        container
            .write_sector(0, 0, 1, &written, Some(false))
            .unwrap();
        // What a later start of the emulator reads from the saved file.
        let saved = D88Container::parse(container.bytes().to_vec()).unwrap();
        for disk in [&container, &saved] {
            assert_eq!(disk.images().len(), 2);
            assert_eq!(disk.sector_data(0, 0, 0), Some(&[0x11; 128][..]));
            assert_eq!(disk.sector_data(0, 0, 1), Some(&written[..]));
            assert_eq!(disk.sector_data(0, 0, 2), Some(&[0x33; 128][..]));
            assert_eq!(disk.sector_data(0, 1, 0), Some(&[0x44; 128][..]));
            assert_eq!(disk.image_bytes(1), Some(&two_sectors(0xb0, false)[..]));
            let sector = &disk.images()[0].sectors(0).unwrap()[1];
            assert_eq!((sector.deleted_mark, sector.status), (0, 0));
            assert_eq!(sector.id, [0, 0, 2, n]);
            assert_eq!(sector.reserved_bytes, [1, 2, 3, 4, 5]);
        }
    }
}

#[test]
fn a_data_field_added_without_a_mark_keeps_the_recorded_one() {
    let mut container = D88Container::parse(missing_data_field(0)).unwrap();
    container
        .replace_sector_data(0, 0, 1, &[0x22; 128])
        .unwrap();
    let sector = &container.images()[0].sectors(0).unwrap()[1];
    assert_eq!((sector.deleted_mark, sector.status), (0x10, 0));
}

#[test]
fn a_sector_without_data_takes_no_other_size() {
    let original = missing_data_field(1);
    let mut container = D88Container::parse(original.clone()).unwrap();
    assert_eq!(
        container.write_sector(0, 0, 1, &[0; 128], Some(false)),
        Err(UpdateError::WrongLength {
            expected: 0,
            actual: 128
        })
    );
    assert_eq!(container.bytes(), original);
}

/// Growing the image must not bring an entry that pointed past its end to life.
#[test]
fn a_format_clears_entries_that_were_ignored_for_pointing_past_the_end() {
    let mut data = two_sectors(0xa0, false);
    let past_end = data.len() as u32 + 100;
    data[0x34..0x38].copy_from_slice(&past_end.to_le_bytes());
    let mut container = D88Container::parse(data).unwrap();
    container.format_track(0, 0, &[[0, 0, 1, 3]], 0xe5).unwrap();
    assert!(container.bytes().len() > past_end as usize);
    assert_eq!(container.images()[0].track_offsets[5], 0);
    assert!(container.images()[0].sectors(5).unwrap().is_empty());
}

#[test]
fn a_state_restores_the_same_container() {
    let config = bincode::config::standard();
    let original = [two_sectors(0xa0, false), two_sectors(0xb0, true)].concat();
    let container = D88Container::parse(original.clone()).unwrap();
    let state = bincode::encode_to_vec(&container, config).unwrap();
    let (restored, used): (D88Container, _) = bincode::decode_from_slice(&state, config).unwrap();
    assert_eq!(used, state.len());
    assert_eq!(restored.bytes(), original);
    assert_eq!(restored.sector_data(1, 0, 1), Some(&[0xb1; 3][..]));
}
