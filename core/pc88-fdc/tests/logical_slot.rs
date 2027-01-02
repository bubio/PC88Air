//! Reads whose EOT is below the start R, as LUXSOR's Disk B issues them
//! (`C6 01 0D 00 11 03 05`). Bubilator88Core (`resolveReadSequence`) treats
//! EOT as a slot count: the read follows the track's physical order up to
//! slot EOT, and Multi-Track continues on head 1 from its first sector.

use pc88_fdc::{BYTE_CYCLES, Fdc, Media, MediaError, Sector, SectorId, Track};

const RECORDS: [u8; 5] = [0x11, 0x12, 0x13, 0x14, 0x15];

/// Both sides of cylinder 0 on unit 0, each sector filled with `head << 4 | slot`.
struct TwoSided {
    heads: [Vec<(SectorId, Vec<u8>)>; 2],
}

impl TwoSided {
    fn luxsor_like() -> Self {
        Self {
            heads: std::array::from_fn(|head| {
                RECORDS
                    .iter()
                    .enumerate()
                    .map(|(slot, &record)| {
                        let id = SectorId {
                            cylinder: 0,
                            head: head as u8,
                            record,
                            size: 0,
                        };
                        (id, vec![(head as u8) << 4 | slot as u8; 128])
                    })
                    .collect()
            }),
        }
    }

    fn side(&self, track: Track) -> Option<&[(SectorId, Vec<u8>)]> {
        (track.unit == 0 && track.cylinder == 0)
            .then(|| self.heads.get(usize::from(track.head)))
            .flatten()
            .map(Vec::as_slice)
    }
}

impl Media for TwoSided {
    fn ready(&self, unit: u8) -> bool {
        unit == 0
    }
    fn write_protected(&self, _: u8) -> bool {
        true
    }
    fn sector_count(&self, track: Track) -> usize {
        self.side(track).map_or(0, <[_]>::len)
    }
    fn sector(&self, track: Track, slot: usize) -> Option<Sector<'_>> {
        let (id, bytes) = self.side(track)?.get(slot)?;
        Some(Sector {
            id: *id,
            bytes,
            deleted: false,
            status: 0,
        })
    }
    fn write_sector(&mut self, _: Track, _: usize, _: &[u8], _: bool) -> Result<(), MediaError> {
        Err(MediaError::WriteProtected)
    }
    fn format_track(&mut self, _: Track, _: &[SectorId], _: u8) -> Result<(), MediaError> {
        Err(MediaError::WriteProtected)
    }
}

fn command(fdc: &mut Fdc, disk: &mut TwoSided, bytes: &[u8]) {
    for &byte in bytes {
        fdc.write_data(byte, disk);
    }
}

/// Drains whole sectors and returns each sector's fill byte.
fn read_sectors(fdc: &mut Fdc, disk: &TwoSided, count: usize) -> Vec<u8> {
    (0..count)
        .map(|_| {
            let bytes: Vec<u8> = (0..128)
                .map(|_| {
                    let byte = fdc.read_data(disk);
                    fdc.advance(BYTE_CYCLES);
                    byte
                })
                .collect();
            assert!(bytes.iter().all(|&byte| byte == bytes[0]), "{bytes:02x?}");
            bytes[0]
        })
        .collect()
}

fn result(fdc: &mut Fdc, disk: &mut TwoSided) -> [u8; 7] {
    assert_eq!(fdc.status() & 0xf0, 0xd0);
    std::array::from_fn(|_| fdc.read_data(disk))
}

/// Multi-track Read Data from R=0x13 with EOT=5.
const MT_READ: [u8; 9] = [0xc6, 0, 0, 0, 0x13, 0, 5, 0x1b, 0xff];

#[test]
fn eot_below_r_reads_to_the_eot_slot_then_all_of_head_one() {
    let mut fdc = Fdc::default();
    let mut disk = TwoSided::luxsor_like();
    command(&mut fdc, &mut disk, &MT_READ);
    assert_eq!(
        read_sectors(&mut fdc, &disk, 8),
        [0x02, 0x03, 0x04, 0x10, 0x11, 0x12, 0x13, 0x14]
    );
}

#[test]
fn eot_below_r_without_tc_reports_the_last_sector_read() {
    let mut fdc = Fdc::default();
    let mut disk = TwoSided::luxsor_like();
    command(&mut fdc, &mut disk, &MT_READ);
    read_sectors(&mut fdc, &disk, 8);
    fdc.advance(800);
    assert_eq!(result(&mut fdc, &mut disk), [0x44, 0x80, 0, 0, 1, 0x15, 0]);
}

#[test]
fn eot_below_r_with_tc_mid_read_reports_the_next_sector() {
    let mut fdc = Fdc::default();
    let mut disk = TwoSided::luxsor_like();
    command(&mut fdc, &mut disk, &MT_READ);
    read_sectors(&mut fdc, &disk, 1);
    fdc.terminal_count();
    assert_eq!(result(&mut fdc, &mut disk), [0, 0, 0, 0, 0, 0x14, 0]);
}

#[test]
fn eot_below_r_with_tc_after_the_last_sector_steps_the_cylinder() {
    let mut fdc = Fdc::default();
    let mut disk = TwoSided::luxsor_like();
    command(&mut fdc, &mut disk, &MT_READ);
    read_sectors(&mut fdc, &disk, 8);
    fdc.terminal_count();
    assert_eq!(result(&mut fdc, &mut disk), [0x04, 0, 0, 1, 1, 1, 0]);
}

#[test]
fn single_track_eot_below_r_stops_at_the_eot_slot() {
    let mut fdc = Fdc::default();
    let mut disk = TwoSided::luxsor_like();
    let mut read = MT_READ;
    read[0] = 0x46;
    read[4] = 0x11;
    read[6] = 3;
    command(&mut fdc, &mut disk, &read);
    assert_eq!(read_sectors(&mut fdc, &disk, 3), [0x00, 0x01, 0x02]);
    fdc.advance(800);
    assert_eq!(result(&mut fdc, &mut disk), [0x40, 0x80, 0, 0, 0, 0x13, 0]);
}
