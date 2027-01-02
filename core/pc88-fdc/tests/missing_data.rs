//! Tracks without IDs, and IDs without a data field after them. The expected
//! results are those of Bubilator88Core's UPD765A tests.

use pc88_fdc::{BYTE_CYCLES, Fdc, Media, MediaError, Sector, SectorId, Track};

struct Entry {
    id: SectorId,
    bytes: Vec<u8>,
    deleted: bool,
    status: u8,
}

/// Cylinder 0 of drive 0.
#[derive(Default)]
struct Disk {
    heads: [Vec<Entry>; 2],
    formatted: Vec<SectorId>,
}

impl Media for Disk {
    fn ready(&self, unit: u8) -> bool {
        unit == 0
    }

    fn write_protected(&self, _unit: u8) -> bool {
        false
    }

    fn sector_count(&self, track: Track) -> usize {
        if track.cylinder == 0 {
            self.heads[usize::from(track.head)].len()
        } else {
            0
        }
    }

    fn sector(&self, track: Track, slot: usize) -> Option<Sector<'_>> {
        let entry = self.heads[usize::from(track.head)].get(slot)?;
        Some(Sector {
            id: entry.id,
            bytes: &entry.bytes,
            deleted: entry.deleted,
            status: entry.status,
        })
    }

    fn write_sector(
        &mut self,
        track: Track,
        slot: usize,
        bytes: &[u8],
        deleted: bool,
    ) -> Result<(), MediaError> {
        let entry = &mut self.heads[usize::from(track.head)][slot];
        entry.bytes = bytes.to_vec();
        entry.deleted = deleted;
        entry.status = 0;
        Ok(())
    }

    fn format_track(
        &mut self,
        _track: Track,
        ids: &[SectorId],
        _fill: u8,
    ) -> Result<(), MediaError> {
        self.formatted = ids.to_vec();
        Ok(())
    }
}

/// A sector of cylinder 0 with N = 0, filled with its R.
fn sector(head: u8, record: u8, size: usize, status: u8) -> Entry {
    Entry {
        id: [0, head, record, 0].into(),
        bytes: vec![record; size],
        deleted: false,
        status,
    }
}

fn disk<const A: usize, const B: usize>(head0: [Entry; A], head1: [Entry; B]) -> Disk {
    Disk {
        heads: [head0.into(), head1.into()],
        formatted: Vec::new(),
    }
}

fn command(fdc: &mut Fdc, disk: &mut Disk, bytes: &[u8]) {
    for &byte in bytes {
        fdc.write_data(byte, disk);
    }
}

fn in_result(fdc: &Fdc) -> bool {
    fdc.status() & 0xf0 == 0xd0
}

fn result(fdc: &mut Fdc, disk: &Disk) -> [u8; 7] {
    assert!(in_result(fdc), "status {:02x}", fdc.status());
    std::array::from_fn(|_| fdc.read_data(disk))
}

/// Runs a command that reads, and returns its data and result.
fn read(fdc: &mut Fdc, disk: &mut Disk, bytes: &[u8]) -> (Vec<u8>, [u8; 7]) {
    command(fdc, disk, bytes);
    let mut data = Vec::new();
    while !in_result(fdc) {
        if fdc.status() & 0x80 != 0 {
            data.push(fdc.read_data(disk));
        } else {
            let wait = fdc.cycles_until_event().expect("the command must end");
            fdc.advance(wait);
        }
    }
    (data, result(fdc, disk))
}

fn write(fdc: &mut Fdc, disk: &mut Disk, bytes: impl IntoIterator<Item = u8>) {
    for byte in bytes {
        assert_eq!(fdc.status() & 0xf0, 0xb0);
        fdc.write_data(byte, disk);
        fdc.advance(BYTE_CYCLES);
    }
}

#[test]
fn a_read_of_a_sector_without_a_data_field_ends_with_an_error_and_no_data() {
    for (status, size, st1, st2) in [
        (0x00, 0, 0x01, 0x01),
        (0xf0, 0, 0x01, 0x01),
        (0xe0, 0, 0x01, 0x01),
        (0xb0, 0, 0x20, 0x20),
        (0xa0, 0, 0x20, 0x00),
        (0xf0, 128, 0x01, 0x01),
    ] {
        // Plain, with SK, and with MT.
        for opcode in [0x46, 0x66, 0xc6] {
            for terminal_count in [false, true] {
                let mut fdc = Fdc::default();
                let mut disk = disk([], [sector(1, 1, size, status)]);
                command(&mut fdc, &mut disk, &[opcode, 4, 0, 1, 1, 0, 1, 0x1b, 0x80]);
                assert_eq!(fdc.status(), 0x70);
                assert!(!fdc.irq());
                if terminal_count {
                    fdc.terminal_count();
                } else {
                    fdc.advance(fdc.cycles_until_event().unwrap());
                }
                assert!(fdc.irq());
                assert_eq!(
                    result(&mut fdc, &disk),
                    [0x44, st1, st2, 0, 1, 1, 0],
                    "{status:02x} {size} {opcode:02x} {terminal_count}"
                );
            }
        }
    }
}

#[test]
fn a_read_stops_at_a_later_sector_without_a_data_field_and_names_it() {
    let mut fdc = Fdc::default();
    let mut one_head = disk(
        [
            sector(0, 1, 128, 0),
            sector(0, 2, 0, 0),
            sector(0, 3, 128, 0),
        ],
        [],
    );
    let (data, ended) = read(
        &mut fdc,
        &mut one_head,
        &[0x46, 0, 0, 0, 1, 0, 3, 0x1b, 0x80],
    );
    assert_eq!(data, [1; 128]);
    assert_eq!(ended, [0x40, 1, 1, 0, 0, 2, 0]);

    let mut both_heads = disk([sector(0, 1, 128, 0)], [sector(1, 1, 0, 0)]);
    let (data, ended) = read(
        &mut fdc,
        &mut both_heads,
        &[0xc6, 0, 0, 0, 1, 0, 1, 0x1b, 0x80],
    );
    assert_eq!(data, [1; 128]);
    assert_eq!(ended, [0x44, 1, 1, 0, 1, 1, 0]);
}

/// As at the end of any read, only a terminal count hides that SK passed over
/// a sector on the way.
#[test]
fn a_sector_skipped_before_the_missing_data_field_sets_the_control_mark() {
    for (terminal_count, st2) in [(false, 0x41), (true, 0x01)] {
        let mut fdc = Fdc::default();
        let deleted = Entry {
            deleted: true,
            ..sector(0, 1, 128, 0)
        };
        let mut disk = disk([deleted, sector(0, 2, 0, 0)], []);
        command(&mut fdc, &mut disk, &[0x66, 0, 0, 0, 1, 0, 2, 0x1b, 0x80]);
        if terminal_count {
            fdc.terminal_count();
        } else {
            fdc.advance(fdc.cycles_until_event().unwrap());
        }
        assert_eq!(result(&mut fdc, &disk), [0x40, 1, st2, 0, 0, 2, 0]);
    }
}

/// EOT < R lets a read start at an ID with another N.
#[test]
fn a_read_at_another_n_takes_the_gap_for_data_unless_the_image_gives_no_mark() {
    let read_n1 = [0x46, 0, 0, 0, 2, 1, 1, 0x1b, 0xff];
    for (status, length, st1, st2) in [(0x00, 256, 0x20, 0), (0xf0, 0, 0x21, 1)] {
        let mut fdc = Fdc::default();
        let mut disk = disk([sector(0, 2, 0, status), sector(0, 3, 128, 0)], []);
        let (data, ended) = read(&mut fdc, &mut disk, &read_n1);
        assert_eq!(data.len(), length, "{status:02x}");
        assert_eq!(ended, [0x40, st1, st2, 0, 0, 2, 1], "{status:02x}");
    }
}

#[test]
fn read_track_passes_over_a_missing_data_field() {
    for (status, size) in [(0x00, 0), (0xb0, 0), (0xf0, 0), (0xf0, 128)] {
        let mut fdc = Fdc::default();
        let mut disk = disk([sector(0, 1, size, status), sector(0, 2, 128, 0)], []);
        let (data, ended) = read(&mut fdc, &mut disk, &[0x42, 0, 0, 0, 1, 0, 2, 0x1b, 0x80]);
        assert_eq!(data.len(), 256);
        assert_eq!(data[128..], [2; 128]);
        assert_eq!(ended[..3], [0x40, 0x80, 0], "{status:02x} {size}");
    }
}

#[test]
fn a_write_gives_a_sector_without_a_data_field_one_of_the_size_of_its_n() {
    for (n, size) in [(0, 128), (3, 1024), (7, 16384), (0xf7, 16384)] {
        let mut fdc = Fdc::default();
        let missing = Entry {
            id: [0, 0, 1, n].into(),
            ..sector(0, 1, 0, 0xf0)
        };
        let recorded = Entry {
            id: [0, 0, 2, n].into(),
            ..sector(0, 2, 5, 0)
        };
        let mut disk = disk([missing, recorded], []);
        command(&mut fdc, &mut disk, &[0x45, 0, 0, 0, 1, n, 2, 0x1b, 0x80]);
        write(&mut fdc, &mut disk, (0..size + 5).map(|index| index as u8));
        assert_eq!(result(&mut fdc, &disk), [0, 0, 0, 0, 0, 2, n]);
        assert!(
            (0..size)
                .map(|index| index as u8)
                .eq(disk.heads[0][0].bytes.iter().copied())
        );
        assert_eq!(disk.heads[0][1].bytes.len(), 5);
    }
}

#[test]
fn a_track_without_ids_has_no_address_mark_and_one_with_others_no_data() {
    let read_data = [0x46, 0, 0, 0, 1, 0, 1, 0x1b, 0x80];
    let read_deleted = [0x4c, 0, 0, 0, 1, 0, 1, 0x1b, 0x80];
    let read_track = [0x42, 0, 0, 0, 1, 0, 1, 0x1b, 0x80];
    let mut fdc = Fdc::default();
    let mut empty = Disk::default();
    for bytes in [read_data, read_deleted, read_track] {
        let (_, ended) = read(&mut fdc, &mut empty, &bytes);
        assert_eq!(ended, [0x40, 1, 0, 0, 0, 1, 0], "{bytes:02x?}");
    }
    let mut other = disk([sector(0, 9, 128, 0)], []);
    for bytes in [read_data, read_deleted] {
        let (_, ended) = read(&mut fdc, &mut other, &bytes);
        assert_eq!(ended, [0x40, 4, 0, 0, 0, 1, 0], "{bytes:02x?}");
    }
}

#[test]
fn read_id_on_a_track_without_ids_names_the_position_and_no_address_mark() {
    let mut fdc = Fdc::default();
    let mut disk = Disk::default();
    command(&mut fdc, &mut disk, &[0x0f, 0, 5]);
    fdc.advance(fdc.cycles_until_event().unwrap());
    command(&mut fdc, &mut disk, &[0x08]);
    let _ = (fdc.read_data(&disk), fdc.read_data(&disk));
    let (_, ended) = read(&mut fdc, &mut disk, &[0x4a, 4]);
    assert_eq!(ended, [0x44, 1, 0, 5, 1, 1, 1]);
}

#[test]
fn a_write_without_its_sector_reports_no_data_and_no_address_mark() {
    for mut disk in [Disk::default(), disk([sector(0, 9, 128, 0)], [])] {
        let mut fdc = Fdc::default();
        command(&mut fdc, &mut disk, &[0x45, 0, 0, 0, 1, 0, 1, 0x1b, 0x80]);
        assert_eq!(result(&mut fdc, &disk), [0x40, 5, 0, 0, 0, 1, 0]);
    }
}

#[test]
fn a_format_accepts_every_n() {
    for command_n in [1, 8, 0xff] {
        let mut fdc = Fdc::default();
        let mut disk = Disk::default();
        command(&mut fdc, &mut disk, &[0x4d, 0, command_n, 2, 0x1b, 0xe5]);
        write(&mut fdc, &mut disk, [0, 0, 1, 8, 0, 0, 2, 0xf7]);
        assert_eq!(result(&mut fdc, &disk), [0, 0, 0, 0, 0, 2, 0xf7]);
        assert_eq!(
            disk.formatted,
            [[0, 0, 1, 8], [0, 0, 2, 0xf7]].map(SectorId::from)
        );
    }
}
