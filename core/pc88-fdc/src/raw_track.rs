//! A plausible MFM track image rebuilt from a D88 sector list.
//!
//! D88 keeps only sector data, but a read whose length exceeds the recorded
//! data field keeps clocking the CRC, gap and next ID bytes off the disk.
//! Copy-protection probes, such as the Read Diagnostic in Might and Magic,
//! check those bytes, so the controller reads them from this synthesized
//! layout instead.

use crate::{Media, Track};

const SYNC: usize = 12;
const ADDRESS_MARK: usize = 3;
const GAP0: usize = 80;
const GAP1: usize = 50;
const GAP2: usize = 22;
const GAP_BYTE: u8 = 0x4e;
/// Raw bytes per revolution of a 300 RPM, 250 kbit/s MFM track.
const TRACK_BYTES: usize = 6250;

/// Returns `length` bytes starting at the data field of `slot`, wrapping at
/// the index like a spinning disk.
pub(crate) fn continuation(
    media: &impl Media,
    track: Track,
    slot: usize,
    length: usize,
) -> Vec<u8> {
    let (bytes, data_positions) = synthesize(media, track);
    let mut position = data_positions[slot];
    let mut out = Vec::with_capacity(length);
    while out.len() < length {
        out.push(bytes[position]);
        position = (position + 1) % bytes.len();
    }
    out
}

fn synthesize(media: &impl Media, track: Track) -> (Vec<u8>, Vec<usize>) {
    let sectors: Vec<_> = (0..media.sector_count(track))
        .filter_map(|slot| media.sector(track, slot))
        .collect();
    let gap3 = gap3(
        sectors.last().map_or(0, |sector| sector.bytes.len()),
        sectors.len(),
    );
    let mut bytes = vec![GAP_BYTE; GAP0];
    bytes.extend([0; SYNC]);
    bytes.extend([0xc2; ADDRESS_MARK]);
    bytes.push(0xfc);
    bytes.extend([GAP_BYTE; GAP1]);
    let mut data_positions = Vec::with_capacity(sectors.len());
    for sector in &sectors {
        let id = sector.id;
        field(
            &mut bytes,
            0xfe,
            &[id.cylinder, id.head, id.record, id.size],
        );
        bytes.extend([GAP_BYTE; GAP2]);
        // The data field starts after its sync and address mark; a sector
        // without data reads from where that field would have been.
        data_positions.push(bytes.len() + SYNC + ADDRESS_MARK + 1);
        if !sector.bytes.is_empty() {
            let mark = if sector.deleted { 0xf8 } else { 0xfb };
            field(&mut bytes, mark, sector.bytes);
            bytes.extend(std::iter::repeat_n(GAP_BYTE, gap3));
        }
    }
    if bytes.len() < TRACK_BYTES {
        bytes.resize(TRACK_BYTES, GAP_BYTE);
    }
    for position in &mut data_positions {
        *position %= bytes.len();
    }
    (bytes, data_positions)
}

/// Appends sync, an address mark, the payload and its CRC.
fn field(bytes: &mut Vec<u8>, mark: u8, payload: &[u8]) {
    bytes.extend([0; SYNC]);
    let mut crc = 0xffff;
    for &byte in [0xa1; ADDRESS_MARK]
        .iter()
        .chain([mark].iter())
        .chain(payload)
    {
        bytes.push(byte);
        crc = crc16(crc, byte);
    }
    bytes.extend(crc.to_be_bytes());
}

/// The gap the common double-density formats leave after each data field.
fn gap3(sector_bytes: usize, sectors: usize) -> usize {
    match (sector_bytes, sectors) {
        (256, 16) => 51,
        (512, 9) => 80,
        (1024, 5) => 116,
        _ => 32,
    }
}

fn crc16(crc: u16, byte: u8) -> u16 {
    (0..8).fold(crc ^ (u16::from(byte) << 8), |crc, _| {
        if crc & 0x8000 != 0 {
            (crc << 1) ^ 0x1021
        } else {
            crc << 1
        }
    })
}
