//! Which sectors Read Data, Read Deleted Data and Write Data take from a track.

use pc88_fdc::{BYTE_CYCLES, Fdc, Media, MediaError, Sector, SectorId, Track};

const READ: u8 = 0x46;
const READ_DELETED: u8 = 0x4c;
const WRITE: u8 = 0x45;
/// The SK bit of the command byte.
const SKIP: u8 = 0x20;

/// The MT bit of the command byte.
const MULTI_TRACK: u8 = 0x80;
/// ST2 bit 6, CM.
const CONTROL_MARK: u8 = 0x40;

/// A one-byte sector on cylinder 0 of unit 0.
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

/// The sectors of each head.
struct Disk([Vec<Entry>; 2]);

impl Media for Disk {
    fn ready(&self, unit: u8) -> bool {
        unit == 0
    }
    fn write_protected(&self, _: u8) -> bool {
        false
    }
    fn sector_count(&self, track: Track) -> usize {
        if (track.unit, track.cylinder) == (0, 0) {
            self.0[usize::from(track.head)].len()
        } else {
            0
        }
    }
    fn sector(&self, track: Track, slot: usize) -> Option<Sector<'_>> {
        if slot >= self.sector_count(track) {
            return None;
        }
        let entry = &self.0[usize::from(track.head)][slot];
        Some(Sector {
            id: SectorId {
                cylinder: 0,
                head: track.head,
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
        track: Track,
        slot: usize,
        bytes: &[u8],
        _: bool,
    ) -> Result<(), MediaError> {
        self.0[usize::from(track.head)][slot].fill = bytes[0];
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

/// Reads up to `limit` bytes, or to the result phase if there are fewer.
fn take(fdc: &mut Fdc, disk: &Disk, limit: usize) -> Vec<u8> {
    let mut bytes = Vec::new();
    for _ in 0..1000 {
        match fdc.status() & 0xf0 {
            0xd0 => return bytes,
            _ if bytes.len() == limit => return bytes,
            0xf0 => bytes.push(fdc.read_data(disk)),
            _ => fdc.advance(BYTE_CYCLES),
        }
    }
    panic!("no result phase after {bytes:x?}");
}

fn result(fdc: &mut Fdc, disk: &Disk) -> [u8; 7] {
    assert_eq!(fdc.status() & 0xf0, 0xd0);
    std::array::from_fn(|_| fdc.read_data(disk))
}

/// Reads records 1 to `eot` without terminal count and returns the bytes and
/// the result.
fn read_heads(heads: [&[Entry]; 2], opcode: u8, eot: u8) -> (Vec<u8>, [u8; 7]) {
    let mut disk = Disk(heads.map(<[Entry]>::to_vec));
    let mut fdc = start(&mut disk, opcode, 0, eot);
    let bytes = take(&mut fdc, &disk, usize::MAX);
    let result = result(&mut fdc, &disk);
    (bytes, result)
}

fn read(entries: &[Entry], opcode: u8, eot: u8) -> Vec<u8> {
    read_heads([entries, &[]], opcode, eot).0
}

/// ST2 when terminal count follows the first `count` bytes.
fn st2_after_terminal_count(entries: &[Entry], opcode: u8, eot: u8, count: usize) -> u8 {
    let mut disk = Disk([entries.to_vec(), Vec::new()]);
    let mut fdc = start(&mut disk, opcode, 0, eot);
    assert_eq!(take(&mut fdc, &disk, count).len(), count);
    fdc.terminal_count();
    let [st0, st1, st2, ..] = result(&mut fdc, &disk);
    assert_eq!([st0 & 0xc0, st1], [0, 0], "terminal count ends normally");
    st2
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
    let mut disk = Disk([vec![normal(1, 0x11)], Vec::new()]);
    let fdc = start(&mut disk, WRITE, 1, 1);
    assert_eq!(
        fdc.status() & 0xf0,
        0xd0,
        "the result phase, not a transfer"
    );
    assert_eq!(disk.0[0][0].fill, 0x11);
}

// uPD765 data sheet, CM: set when a deleted sector is encountered, passed over
// or not. Tables 5-4 and 5-5 of the 82077AA data sheet say so for SK = 1.
#[test]
fn passing_over_a_sector_sets_the_control_mark_wherever_it_is() {
    let (n, d) = (normal, deleted);
    for (place, track) in [
        ("first", [d(1, 0x11), n(2, 0x22), n(3, 0x33)]),
        ("middle", [n(1, 0x11), d(2, 0x22), n(3, 0x33)]),
        ("last", [n(1, 0x11), n(2, 0x22), d(3, 0x33)]),
    ] {
        let (bytes, [st0, st1, st2, ..]) = read_heads([&track, &[]], READ | SKIP, 3);
        assert_eq!(bytes.len(), 2, "{place}");
        // The read ends at EOT, as it does with nothing passed over.
        assert_eq!([st0, st1, st2], [0x40, 0x80, CONTROL_MARK], "{place}");
    }
}

#[test]
fn passing_over_a_normal_sector_sets_the_control_mark_for_read_deleted_data() {
    let track = [deleted(1, 0x11), normal(2, 0x22), deleted(3, 0x33)];
    let (_, result) = read_heads([&track, &[]], READ_DELETED | SKIP, 3);
    assert_eq!(result[2], CONTROL_MARK);
}

#[test]
fn a_read_with_sk_that_passes_over_nothing_leaves_the_control_mark_clear() {
    let head = [normal(1, 0x11), normal(2, 0x22)];
    for opcode in [READ | SKIP, READ | SKIP | MULTI_TRACK] {
        let (_, result) = read_heads([&head, &head], opcode, 2);
        assert_eq!(result[2], 0, "{opcode:02x}");
    }
}

#[test]
fn a_multi_track_read_sets_the_control_mark_for_either_head() {
    let plain = [normal(1, 0x11), normal(2, 0x22)];
    let marked = [deleted(1, 0x33), deleted(2, 0x44)];
    for heads in [[&marked, &plain], [&plain, &marked]] {
        let (bytes, result) = read_heads(heads.map(|head| &head[..]), READ | SKIP | MULTI_TRACK, 2);
        assert_eq!(bytes, [0x11, 0x22]);
        assert_eq!(result[2], CONTROL_MARK);
    }
}

#[test]
fn a_missing_record_keeps_the_control_mark_of_the_sector_before_it() {
    let track = [normal(1, 0x11), deleted(2, 0x22)];
    let (_, [st0, st1, st2, _, _, record, _]) = read_heads([&track, &[]], READ | SKIP, 3);
    assert_eq!([st0, st1, st2, record], [0x40, 0x04, CONTROL_MARK, 3]);
}

#[test]
fn a_missing_record_alone_leaves_the_control_mark_clear() {
    let (_, result) = read_heads([&[normal(1, 0x11)], &[]], READ | SKIP, 2);
    assert_eq!(result[1..3], [0x04, 0]);
}

#[test]
fn terminal_count_before_the_marked_sector_leaves_the_control_mark_clear() {
    let middle = [normal(1, 0x11), deleted(2, 0x22), normal(3, 0x33)];
    assert_eq!(st2_after_terminal_count(&middle, READ | SKIP, 3, 1), 0);
    let last = [normal(1, 0x11), deleted(2, 0x22)];
    assert_eq!(st2_after_terminal_count(&last, READ | SKIP, 2, 1), 0);
}

#[test]
fn terminal_count_after_the_marked_sector_keeps_the_control_mark() {
    let track = [normal(1, 0x11), deleted(2, 0x22), normal(3, 0x33)];
    assert_eq!(
        st2_after_terminal_count(&track, READ | SKIP, 3, 2),
        CONTROL_MARK
    );
}
