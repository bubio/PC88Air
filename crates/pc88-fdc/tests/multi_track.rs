//! Multi-Track commands cover both sides of a cylinder with one command.
//! 摩訶迦羅 writes its player disk this way and then reads it back.

use pc88_fdc::{BYTE_CYCLES, Fdc, Media, MediaError, Sector, SectorId, Track};

const BLANK: u8 = 0xe5;
/// Multi-Track Write Data of records 1 and 2, 128 bytes each.
const WRITE: [u8; 9] = [0xc5, 0, 0, 0, 1, 0, 2, 0x1b, 0x80];

/// Two sectors a side on cylinder 0 of unit 0.
struct TwoSided {
    heads: [[[u8; 128]; 2]; 2],
}

impl TwoSided {
    fn new() -> Self {
        Self {
            heads: [[[BLANK; 128]; 2]; 2],
        }
    }

    /// The first byte of each sector, which the tests write whole.
    fn fills(&self) -> [[u8; 2]; 2] {
        self.heads.map(|sectors| {
            sectors.map(|bytes| {
                assert_eq!(bytes, [bytes[0]; 128]);
                bytes[0]
            })
        })
    }
}

impl Media for TwoSided {
    fn ready(&self, unit: u8) -> bool {
        unit == 0
    }
    fn write_protected(&self, _: u8) -> bool {
        false
    }
    fn sector_count(&self, track: Track) -> usize {
        if track.unit == 0 && track.cylinder == 0 {
            2
        } else {
            0
        }
    }
    fn sector(&self, track: Track, slot: usize) -> Option<Sector<'_>> {
        (slot < self.sector_count(track)).then(|| Sector {
            id: SectorId {
                cylinder: 0,
                head: track.head,
                record: slot as u8 + 1,
                size: 0,
            },
            bytes: &self.heads[usize::from(track.head)][slot],
            deleted: false,
            status: 0,
        })
    }
    fn write_sector(
        &mut self,
        track: Track,
        slot: usize,
        bytes: &[u8],
        _: bool,
    ) -> Result<(), MediaError> {
        self.heads[usize::from(track.head)][slot].copy_from_slice(bytes);
        Ok(())
    }
    fn format_track(&mut self, _: Track, _: &[SectorId], _: u8) -> Result<(), MediaError> {
        Err(MediaError::WriteFailed)
    }
}

/// Starts `command` and fills one sector with each value.
fn write(fdc: &mut Fdc, disk: &mut TwoSided, command: [u8; 9], values: &[u8]) {
    for byte in command {
        fdc.write_data(byte, disk);
    }
    for &value in values {
        for _ in 0..128 {
            fdc.write_data(value, disk);
            fdc.advance(BYTE_CYCLES);
        }
    }
}

fn result(fdc: &mut Fdc, disk: &TwoSided) -> [u8; 7] {
    assert_eq!(fdc.status() & 0xf0, 0xd0);
    std::array::from_fn(|_| fdc.read_data(disk))
}

#[test]
fn a_multi_track_write_goes_on_to_head_one_after_eot() {
    let mut fdc = Fdc::default();
    let mut disk = TwoSided::new();
    write(&mut fdc, &mut disk, WRITE, &[1, 2, 3, 4]);
    assert_eq!(disk.fills(), [[1, 2], [3, 4]]);
    assert_eq!(&result(&mut fdc, &disk)[..3], &[4, 0, 0]);
}

#[test]
fn tc_after_the_last_sector_of_head_zero_reports_head_zero() {
    let mut fdc = Fdc::default();
    let mut disk = TwoSided::new();
    write(&mut fdc, &mut disk, WRITE, &[1, 2]);
    fdc.terminal_count();
    assert_eq!(disk.fills(), [[1, 2], [BLANK, BLANK]]);
    assert_eq!(&result(&mut fdc, &disk)[..3], &[0, 0, 0]);
}

#[test]
fn a_multi_track_write_from_a_later_record_starts_head_one_at_record_one() {
    let mut fdc = Fdc::default();
    let mut disk = TwoSided::new();
    let mut from_record_two = WRITE;
    from_record_two[4] = 2;
    write(&mut fdc, &mut disk, from_record_two, &[2, 3, 4]);
    assert_eq!(disk.fills(), [[BLANK, 2], [3, 4]]);
    assert_eq!(&result(&mut fdc, &disk)[..3], &[4, 0, 0]);
}

#[test]
fn a_multi_track_read_from_a_later_record_starts_head_one_at_record_one() {
    let mut fdc = Fdc::default();
    let mut disk = TwoSided::new();
    disk.heads = [[[1; 128], [2; 128]], [[3; 128], [4; 128]]];
    for byte in [0xc6, 0, 0, 0, 2, 0, 2, 0x1b, 0x80] {
        fdc.write_data(byte, &mut disk);
    }
    let sectors = [(); 3].map(|()| {
        [(); 128].map(|()| {
            let byte = fdc.read_data(&disk);
            fdc.advance(BYTE_CYCLES);
            byte
        })
    });
    assert_eq!(sectors, [[2; 128], [3; 128], [4; 128]]);
}
