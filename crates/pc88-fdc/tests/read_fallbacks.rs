//! Read Data cases where Bubilator88Core (`executeRead`,
//! `resolveReadCandidate`) accepts a sector that the commanded CHRN and the
//! head position alone would not find.

use pc88_fdc::{BYTE_CYCLES, Fdc, Media, MediaError, Sector, SectorId, Track};

type Sectors = Vec<(SectorId, Vec<u8>)>;

/// Tracks of unit 0 by (cylinder, head), each sector filled with
/// `fill(cylinder, head, slot)`.
#[derive(Default)]
struct Disk {
    tracks: Vec<((u8, u8), Sectors)>,
}

fn fill(cylinder: u8, head: u8, slot: usize) -> u8 {
    (cylinder & 0x0f) << 4 | head << 3 | slot as u8
}

impl Disk {
    /// Adds a track at the physical `cylinder` and `head` whose sectors carry
    /// `ids` as (C, R, N), with H equal to the physical head.
    fn track(mut self, cylinder: u8, head: u8, ids: &[(u8, u8, u8)]) -> Self {
        let sectors = ids
            .iter()
            .enumerate()
            .map(|(slot, &(c, r, n))| {
                let id = SectorId {
                    cylinder: c,
                    head,
                    record: r,
                    size: n,
                };
                (id, vec![fill(cylinder, head, slot); 0x80 << n])
            })
            .collect();
        self.tracks.push(((cylinder, head), sectors));
        self
    }

    fn side(&self, track: Track) -> Option<&[(SectorId, Vec<u8>)]> {
        (track.unit == 0)
            .then(|| {
                self.tracks
                    .iter()
                    .find(|(at, _)| *at == (track.cylinder, track.head))
            })
            .flatten()
            .map(|(_, sectors)| sectors.as_slice())
    }
}

impl Media for Disk {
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

fn command(fdc: &mut Fdc, disk: &mut Disk, bytes: &[u8]) {
    for &byte in bytes {
        fdc.write_data(byte, disk);
    }
}

/// Moves unit 0's head to `cylinder` and consumes the seek interrupt.
fn seek(fdc: &mut Fdc, disk: &mut Disk, cylinder: u8) {
    command(fdc, disk, &[0x0f, 0, cylinder]);
    while let Some(cycles) = fdc.cycles_until_event() {
        fdc.advance(cycles);
    }
    command(fdc, disk, &[0x08]);
    let sense = [fdc.read_data(disk), fdc.read_data(disk)];
    assert_eq!(sense, [0x20, cylinder]);
}

/// Single-track Read Data of unit 0, head 0.
fn read(c: u8, r: u8, n: u8, eot: u8) -> [u8; 9] {
    [0x46, 0, c, 0, r, n, eot, 0x1b, 0xff]
}

fn read_bytes(fdc: &mut Fdc, disk: &Disk, count: usize) -> Vec<u8> {
    (0..count)
        .map(|_| {
            let byte = fdc.read_data(disk);
            fdc.advance(BYTE_CYCLES);
            byte
        })
        .collect()
}

/// The result after the read runs to EOT without terminal count.
fn result_at_eot(fdc: &mut Fdc, disk: &mut Disk) -> [u8; 7] {
    fdc.advance(800);
    result(fdc, disk)
}

fn result(fdc: &mut Fdc, disk: &mut Disk) -> [u8; 7] {
    assert_eq!(fdc.status() & 0xf0, 0xd0);
    std::array::from_fn(|_| fdc.read_data(disk))
}

const LUXSOR_RECORDS: [(u8, u8, u8); 5] = [
    (0, 0x11, 0),
    (0, 0x12, 0),
    (0, 0x13, 0),
    (0, 0x14, 0),
    (0, 0x15, 0),
];

#[test]
fn an_eot_below_r_read_with_a_larger_n_pads_the_first_slot_and_reads_on() {
    let mut fdc = Fdc::default();
    let mut disk = Disk::default().track(0, 0, &LUXSOR_RECORDS);
    command(&mut fdc, &mut disk, &read(0, 0x13, 1, 5));
    let first = read_bytes(&mut fdc, &disk, 0x100);
    assert_eq!(first[..0x80], [fill(0, 0, 2); 0x80]);
    // The data CRC, the 32-byte gap, then the next sector's ID sync.
    assert_eq!(first[0x82..0xa2], [0x4e; 0x20]);
    assert_eq!(first[0xa2..0xae], [0; 12]);
    assert_eq!(read_bytes(&mut fdc, &disk, 0x80), [fill(0, 0, 3); 0x80]);
    assert_eq!(read_bytes(&mut fdc, &disk, 0x80), [fill(0, 0, 4); 0x80]);
}

#[test]
fn an_eot_below_r_read_with_a_larger_n_reports_a_data_error_and_the_command_chrn() {
    let mut fdc = Fdc::default();
    let mut disk = Disk::default().track(0, 0, &LUXSOR_RECORDS);
    command(&mut fdc, &mut disk, &read(0, 0x13, 1, 5));
    read_bytes(&mut fdc, &disk, 0x200);
    assert_eq!(
        result_at_eot(&mut fdc, &mut disk),
        [0x40, 0x20, 0, 0, 0, 0x13, 1]
    );
}

#[test]
fn a_read_with_the_wrong_n_finds_no_data_below_cylinder_0x20() {
    let mut fdc = Fdc::default();
    let mut disk = Disk::default().track(0, 0, &[(0, 1, 0)]);
    command(&mut fdc, &mut disk, &read(0, 1, 1, 1));
    assert_eq!(result(&mut fdc, &mut disk), [0x40, 0x04, 0, 0, 0, 1, 1]);
}

#[test]
fn a_read_with_the_wrong_n_from_cylinder_0x20_reads_the_commanded_length() {
    let mut fdc = Fdc::default();
    let mut disk = Disk::default().track(0x20, 0, &[(0x20, 1, 0)]);
    seek(&mut fdc, &mut disk, 0x20);
    command(&mut fdc, &mut disk, &read(0x20, 1, 1, 1));
    let bytes = read_bytes(&mut fdc, &disk, 0x100);
    assert_eq!(bytes[..0x80], [fill(0x20, 0, 0); 0x80]);
    assert_eq!(
        result_at_eot(&mut fdc, &mut disk),
        [0x40, 0x20, 0, 0x20, 0, 1, 1]
    );
}

#[test]
fn a_high_r_probe_with_eot_below_r_still_needs_the_exact_n() {
    // XYLOS reads R=0xF6 with N=2 and expects the N=1 sector not to be found.
    let mut fdc = Fdc::default();
    let mut disk = Disk::default().track(0x20, 0, &[(0x20, 0xf6, 1)]);
    seek(&mut fdc, &mut disk, 0x20);
    command(&mut fdc, &mut disk, &read(0x20, 0xf6, 2, 1));
    assert_eq!(
        result(&mut fdc, &mut disk),
        [0x40, 0x04, 0, 0x20, 0, 0xf6, 2]
    );
}

#[test]
fn reading_r1_from_a_track_whose_only_sector_is_r0_reads_that_sector() {
    let mut fdc = Fdc::default();
    let mut disk = Disk::default().track(0, 0, &[(0, 0, 1)]);
    command(&mut fdc, &mut disk, &read(0, 1, 1, 1));
    assert_eq!(read_bytes(&mut fdc, &disk, 0x100), [fill(0, 0, 0); 0x100]);
    assert_eq!(
        result_at_eot(&mut fdc, &mut disk),
        [0x40, 0x80, 0, 0, 0, 0, 1]
    );
}

#[test]
fn tc_after_a_lone_r0_sector_steps_the_cylinder() {
    let mut fdc = Fdc::default();
    let mut disk = Disk::default().track(0, 0, &[(0, 0, 1)]);
    command(&mut fdc, &mut disk, &read(0, 1, 1, 1));
    read_bytes(&mut fdc, &disk, 0x100);
    fdc.terminal_count();
    assert_eq!(result(&mut fdc, &mut disk), [0, 0, 0, 1, 0, 1, 1]);
}

#[test]
fn a_lone_r0_sector_with_another_n_is_not_found() {
    let mut fdc = Fdc::default();
    let mut disk = Disk::default().track(0, 0, &[(0, 0, 0)]);
    command(&mut fdc, &mut disk, &read(0, 1, 1, 1));
    assert_eq!(result(&mut fdc, &mut disk), [0x40, 0x04, 0, 0, 0, 1, 1]);
}

const CYLINDER_2: [(u8, u8, u8); 3] = [(2, 1, 0), (2, 2, 0), (2, 3, 0)];

#[test]
fn a_read_missing_at_the_head_uses_the_commanded_cylinder() {
    let mut fdc = Fdc::default();
    let mut disk = Disk::default()
        .track(0, 0, &[(0, 1, 0)])
        .track(2, 0, &CYLINDER_2);
    command(&mut fdc, &mut disk, &read(2, 1, 0, 3));
    let bytes = read_bytes(&mut fdc, &disk, 0x180);
    assert_eq!(bytes[0x100..], [fill(2, 0, 2); 0x80]);
}

#[test]
fn the_commanded_cylinder_wins_when_it_reads_more() {
    let mut fdc = Fdc::default();
    let mut disk = Disk::default()
        .track(0, 0, &[(2, 1, 0)])
        .track(2, 0, &CYLINDER_2);
    command(&mut fdc, &mut disk, &read(2, 1, 0, 3));
    assert_eq!(read_bytes(&mut fdc, &disk, 0x80), [fill(2, 0, 0); 0x80]);
}

#[test]
fn the_head_position_wins_a_tie() {
    let mut fdc = Fdc::default();
    let mut disk = Disk::default()
        .track(0, 0, &CYLINDER_2)
        .track(2, 0, &CYLINDER_2);
    command(&mut fdc, &mut disk, &read(2, 1, 0, 3));
    assert_eq!(read_bytes(&mut fdc, &disk, 0x80), [fill(0, 0, 0); 0x80]);
}

#[test]
fn an_eot_below_r_read_missing_at_the_head_uses_the_commanded_cylinder() {
    let records = LUXSOR_RECORDS.map(|(_, r, n)| (2, r, n));
    let mut fdc = Fdc::default();
    let mut disk = Disk::default()
        .track(0, 0, &LUXSOR_RECORDS)
        .track(2, 0, &records);
    command(&mut fdc, &mut disk, &read(2, 0x13, 0, 5));
    assert_eq!(read_bytes(&mut fdc, &disk, 0x80), [fill(2, 0, 2); 0x80]);
}
