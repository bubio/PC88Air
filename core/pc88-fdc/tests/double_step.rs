//! Port F4's TD bit: with it clear, Bubilator88Core also looks for a sector on
//! the double-stepped track (physical cylinder 2C). ディガンの魔石's user disk is
//! a 2DD image whose logical cylinder C sits there, while cylinder C holds
//! leftover sectors from another layout.

use pc88_fdc::{BYTE_CYCLES, Fdc, Media, MediaError, Sector, SectorId, Track};

type Sectors = Vec<(SectorId, Vec<u8>)>;

/// Unit 0's tracks by physical (cylinder, head), one N=1 sector per R.
#[derive(Default)]
struct Disk {
    tracks: Vec<((u8, u8), Sectors)>,
    writes: Vec<(Track, usize, Vec<u8>)>,
}

impl Disk {
    /// A track at physical `cylinder`, head 0, whose sectors carry C=`c`,
    /// R=1..=`records` and are filled with `fill`.
    fn track(mut self, cylinder: u8, c: u8, records: u8, fill: u8) -> Self {
        let sectors = (1..=records)
            .map(|record| {
                let id = SectorId {
                    cylinder: c,
                    head: 0,
                    record,
                    size: 1,
                };
                (id, vec![fill; 0x100])
            })
            .collect();
        self.tracks.push(((cylinder, 0), sectors));
        self
    }

    fn side(&self, track: Track) -> Option<&[(SectorId, Vec<u8>)]> {
        let (_, sectors) = self
            .tracks
            .iter()
            .find(|(at, _)| track.unit == 0 && *at == (track.cylinder, track.head))?;
        Some(sectors)
    }
}

impl Media for Disk {
    fn ready(&self, unit: u8) -> bool {
        unit == 0
    }
    fn write_protected(&self, _: u8) -> bool {
        false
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
    fn write_sector(
        &mut self,
        track: Track,
        slot: usize,
        bytes: &[u8],
        _: bool,
    ) -> Result<(), MediaError> {
        self.writes.push((track, slot, bytes.to_vec()));
        Ok(())
    }
    fn format_track(&mut self, _: Track, _: &[SectorId], _: u8) -> Result<(), MediaError> {
        Err(MediaError::WriteFailed)
    }
}

fn command(fdc: &mut Fdc, disk: &mut Disk, bytes: &[u8]) {
    for &byte in bytes {
        fdc.write_data(byte, disk);
    }
}

fn seek(fdc: &mut Fdc, disk: &mut Disk, cylinder: u8) {
    command(fdc, disk, &[0x0f, 0, cylinder]);
    while let Some(cycles) = fdc.cycles_until_event() {
        fdc.advance(cycles);
    }
    command(fdc, disk, &[0x08]);
    let sense = [fdc.read_data(disk), fdc.read_data(disk)];
    assert_eq!(sense, [0x20, cylinder]);
}

/// A controller whose unit 0 sits on `cylinder` after port F4 got `control`.
fn fdc_at(disk: &mut Disk, control: u8, cylinder: u8) -> Fdc {
    let mut fdc = Fdc::default();
    fdc.set_drive_control(control);
    seek(&mut fdc, disk, cylinder);
    fdc
}

/// ディガンの魔石's layout: cylinder 6 holds C=3, physical cylinder 12 holds C=6.
fn user_disk() -> Disk {
    Disk::default().track(6, 3, 5, 0x33).track(12, 6, 5, 0x66)
}

/// Starts single-sector Read Data of C, R=2 on head 0.
fn read(fdc: &mut Fdc, disk: &mut Disk, c: u8) {
    command(fdc, disk, &[0x46, 0, c, 0, 2, 1, 2, 0x1b, 0xff]);
}

#[test]
fn a_clear_td_bit_reads_the_sector_from_the_double_stepped_track() {
    let mut disk = user_disk();
    let mut fdc = fdc_at(&mut disk, 0x00, 6);
    read(&mut fdc, &mut disk, 6);
    assert_eq!(fdc.read_data(&disk), 0x66);
}

#[test]
fn a_set_td_bit_reads_only_the_pcn_track() {
    let mut disk = user_disk();
    let mut fdc = fdc_at(&mut disk, 0x04, 6);
    read(&mut fdc, &mut disk, 6);
    let result: [u8; 7] = std::array::from_fn(|_| fdc.read_data(&disk));
    assert_eq!(result, [0x40, 0x04, 0, 6, 0, 2, 1]);
}

#[test]
fn the_pcn_track_wins_when_it_holds_the_exact_sector() {
    let mut disk = Disk::default().track(6, 6, 5, 0x60).track(12, 6, 5, 0x66);
    let mut fdc = fdc_at(&mut disk, 0x00, 6);
    read(&mut fdc, &mut disk, 6);
    assert_eq!(fdc.read_data(&disk), 0x60);
}

#[test]
fn a_write_missing_from_the_pcn_track_goes_to_the_double_stepped_track() {
    let mut disk = user_disk();
    let mut fdc = fdc_at(&mut disk, 0x00, 6);
    command(&mut fdc, &mut disk, &[0x45, 0, 6, 0, 2, 1, 2, 0x1b, 0xff]);
    for _ in 0..0x100 {
        fdc.write_data(0xaa, &mut disk);
        fdc.advance(BYTE_CYCLES);
    }
    let written: Vec<_> = disk
        .writes
        .iter()
        .map(|(track, slot, _)| (track.cylinder, *slot))
        .collect();
    assert_eq!(written, [(12, 1)]);
}

#[test]
fn read_id_on_an_empty_pcn_track_reports_the_double_stepped_track() {
    let mut disk = Disk::default().track(12, 6, 1, 0x66);
    let mut fdc = fdc_at(&mut disk, 0x00, 6);
    command(&mut fdc, &mut disk, &[0x4a, 0]);
    while fdc.status() & 0xf0 != 0xd0 {
        let cycles = fdc.cycles_until_event().expect("Read ID ends");
        fdc.advance(cycles);
    }
    let result: [u8; 7] = std::array::from_fn(|_| fdc.read_data(&disk));
    assert_eq!(result, [0, 0, 0, 6, 0, 1, 1]);
}
