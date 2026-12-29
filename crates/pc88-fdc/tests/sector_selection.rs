//! Which sectors Read Data, Read Deleted Data and Write Data take from a track.

use pc88_fdc::{BYTE_CYCLES, Fdc, Media, MediaError, Sector, SectorId, Track};

const READ: u8 = 0x46;
const READ_DELETED: u8 = 0x4c;
const WRITE: u8 = 0x45;
/// The SK bit of the command byte.
const SKIP: u8 = 0x20;

/// A one-byte sector on cylinder 0, head 0 of unit 0.
#[derive(Clone, Copy)]
struct Entry {
    record: u8,
    fill: u8,
    deleted: bool,
    status: u8,
}

const fn normal(record: u8, fill: u8) -> Entry {
    Entry {
        record,
        fill,
        deleted: false,
        status: 0,
    }
}

const fn deleted(record: u8, fill: u8) -> Entry {
    Entry {
        deleted: true,
        ..normal(record, fill)
    }
}

/// Some D88 images record the deleted mark only as status 10h.
const fn status_10(record: u8, fill: u8) -> Entry {
    Entry {
        status: 0x10,
        ..normal(record, fill)
    }
}

struct Disk(Vec<Entry>);

impl Media for Disk {
    fn ready(&self, unit: u8) -> bool {
        unit == 0
    }
    fn write_protected(&self, _: u8) -> bool {
        false
    }
    fn sector_count(&self, track: Track) -> usize {
        if (track.unit, track.cylinder, track.head) == (0, 0, 0) {
            self.0.len()
        } else {
            0
        }
    }
    fn sector(&self, track: Track, slot: usize) -> Option<Sector<'_>> {
        if slot >= self.sector_count(track) {
            return None;
        }
        let entry = &self.0[slot];
        Some(Sector {
            id: SectorId {
                cylinder: 0,
                head: 0,
                record: entry.record,
                size: 0,
            },
            bytes: std::slice::from_ref(&entry.fill),
            deleted: entry.deleted,
            status: entry.status,
        })
    }
    fn write_sector(
        &mut self,
        _: Track,
        slot: usize,
        bytes: &[u8],
        _: bool,
    ) -> Result<(), MediaError> {
        self.0[slot].fill = bytes[0];
        Ok(())
    }
    fn format_track(&mut self, _: Track, _: &[SectorId], _: u8) -> Result<(), MediaError> {
        Err(MediaError::WriteFailed)
    }
}

/// Starts `opcode` on records 1 to `eot`, whose N is `size`.
fn start(disk: &mut Disk, opcode: u8, size: u8, eot: u8) -> Fdc {
    let mut fdc = Fdc::default();
    for byte in [opcode, 0, 0, 0, 1, size, eot, 0x1b, 1] {
        fdc.write_data(byte, disk);
    }
    fdc
}

/// Reads records 1 to `eot` and returns the bytes before the result phase.
fn read(entries: &[Entry], opcode: u8, eot: u8) -> Vec<u8> {
    let mut disk = Disk(entries.to_vec());
    let mut fdc = start(&mut disk, opcode, 0, eot);
    let mut bytes = Vec::new();
    for _ in 0..1000 {
        match fdc.status() & 0xf0 {
            0xf0 => bytes.push(fdc.read_data(&disk)),
            0xd0 => return bytes,
            _ => fdc.advance(BYTE_CYCLES),
        }
    }
    panic!("no result phase after {bytes:x?}");
}

#[test]
fn read_data_with_sk_passes_over_deleted_sectors() {
    let track = [normal(1, 0x11), deleted(2, 0x22), normal(3, 0x33)];
    assert_eq!(read(&track, READ | SKIP, 3), [0x11, 0x33]);
}

#[test]
fn read_data_with_sk_passes_over_sectors_with_status_10() {
    let track = [normal(1, 0x11), status_10(2, 0x22), normal(3, 0x33)];
    assert_eq!(read(&track, READ | SKIP, 3), [0x11, 0x33]);
}

#[test]
fn read_deleted_data_with_sk_passes_over_normal_sectors() {
    let track = [deleted(1, 0x11), normal(2, 0x22), status_10(3, 0x33)];
    assert_eq!(read(&track, READ_DELETED | SKIP, 3), [0x11, 0x33]);
}

#[test]
fn reads_without_sk_take_sectors_with_either_mark() {
    let track = [normal(1, 0x11), deleted(2, 0x22), normal(3, 0x33)];
    for opcode in [READ, READ_DELETED] {
        assert_eq!(read(&track, opcode, 3), [0x11, 0x22, 0x33], "{opcode:02x}");
    }
}

#[test]
fn the_next_record_is_searched_from_the_slot_after_the_current_one() {
    let track = [normal(2, 0xaa), normal(1, 0x11), normal(2, 0xbb)];
    assert_eq!(read(&track, READ, 2), [0x11, 0xbb]);
}

#[test]
fn the_search_for_the_next_record_wraps_around_the_track() {
    let track = [normal(2, 0xaa), normal(3, 0xcc), normal(1, 0x11)];
    assert_eq!(read(&track, READ, 2), [0x11, 0xaa]);
}

// Unlike some reads, Bubilator88Core's `resolveWriteSequence` always needs the
// commanded N in the first sector.
#[test]
fn a_write_needs_the_commanded_size_in_its_first_sector() {
    let mut disk = Disk(vec![normal(1, 0x11)]);
    let fdc = start(&mut disk, WRITE, 1, 1);
    assert_eq!(
        fdc.status() & 0xf0,
        0xd0,
        "the result phase, not a transfer"
    );
    assert_eq!(disk.0[0].fill, 0x11);
}
