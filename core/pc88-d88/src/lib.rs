//! D88 container validation and lossless updates to existing sector data.

use std::fmt;
use std::ops::Range;

pub const HEADER_SIZE: usize = 0x2b0;
pub const TRACK_COUNT: usize = 164;
const SHORT_HEADER_SIZE: usize = 0x2a0;
const SHORT_TRACK_COUNT: usize = 160;
const SECTOR_HEADER_SIZE: usize = 16;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ParseError {
    ImageHeader { image: usize },
    ImageSize { image: usize, declared: usize },
    TrackOffset { image: usize, track: usize },
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::ImageHeader { image } => write!(f, "missing D88 header for image {image}"),
            Self::ImageSize { image, declared } => {
                write!(f, "invalid D88 image {image} size: {declared} bytes")
            }
            Self::TrackOffset { image, track } => {
                write!(f, "invalid track {track} offset in D88 image {image}")
            }
        }
    }
}

impl std::error::Error for ParseError {}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UpdateError {
    MissingSector,
    WriteProtected,
    WrongLength { expected: usize, actual: usize },
    InvalidTrack,
}

/// A sector in physical order, including the archived size and ID fields.
#[derive(Debug)]
pub struct Sector {
    pub id: [u8; 4],
    pub sector_count: u16,
    pub density: u8,
    pub deleted_mark: u8,
    pub status: u8,
    pub reserved_bytes: [u8; 5],
    data: Range<usize>,
}

/// Metadata and track offsets relative to this image in the container.
#[derive(Debug)]
pub struct D88Image {
    name: [u8; 17],
    pub reserved_bytes: [u8; 9],
    pub write_protected: bool,
    pub disk_type: u8,
    pub declared_size: usize,
    pub track_offsets: [u32; TRACK_COUNT],
    tracks: [Vec<Sector>; TRACK_COUNT],
    /// Where each track's slot in the container ends; a last payload may run past it.
    track_ends: [usize; TRACK_COUNT],
    track_count: usize,
    extent: Range<usize>,
}

impl D88Image {
    /// Returns the original encoded name up to its first NUL.
    pub fn name_bytes(&self) -> &[u8] {
        self.name
            .split(|&byte| byte == 0)
            .next()
            .unwrap_or_default()
    }

    pub fn sectors(&self, track: usize) -> Option<&[Sector]> {
        self.tracks[..self.track_count]
            .get(track)
            .map(Vec::as_slice)
    }
}

/// A single file containing one or more sequential D88 images.
#[derive(Debug)]
pub struct D88Container {
    source_bytes: Vec<u8>,
    images: Vec<D88Image>,
}

impl D88Container {
    /// Validates each image against its own extent before accepting the file.
    ///
    /// # Errors
    ///
    /// Reports the first image's header, size or track error. Data after at
    /// least one valid image that does not parse as another image ends the
    /// container instead of failing it.
    pub fn parse(source_bytes: Vec<u8>) -> Result<Self, ParseError> {
        if source_bytes.is_empty() {
            return Err(ParseError::ImageHeader { image: 0 });
        }
        let mut images = Vec::new();
        let mut start = 0;
        while start < source_bytes.len() {
            let image = images.len();
            match parse_next_image(&source_bytes[start..], start, image) {
                Ok((parsed, declared)) => {
                    images.push(parsed);
                    start += declared;
                }
                // Like Bubilator88Core's parseAll, bytes after a valid image that
                // do not form another image (e.g. appended notes) are ignored but
                // kept in `bytes()` so saving preserves them.
                Err(_) if !images.is_empty() => break,
                Err(error) => return Err(error),
            }
        }
        Ok(Self {
            source_bytes,
            images,
        })
    }

    pub fn images(&self) -> &[D88Image] {
        &self.images
    }

    pub fn bytes(&self) -> &[u8] {
        &self.source_bytes
    }

    pub fn image_bytes(&self, image: usize) -> Option<&[u8]> {
        self.images
            .get(image)
            .map(|image| &self.source_bytes[image.extent.clone()])
    }

    /// Finds an existing sector by ordinal, retaining duplicate on-disk IDs.
    pub fn sector_data(&self, image: usize, track: usize, sector: usize) -> Option<&[u8]> {
        let span = &self.images.get(image)?.sectors(track)?.get(sector)?.data;
        self.source_bytes.get(span.clone())
    }

    /// Updates exactly one payload while preserving its reserved bytes and neighbors.
    /// A sector without a payload can get one of the size its N gives.
    ///
    /// # Errors
    ///
    /// Rejects a missing, protected or differently sized sector.
    pub fn replace_sector_data(
        &mut self,
        image: usize,
        track: usize,
        sector: usize,
        bytes: &[u8],
    ) -> Result<(), UpdateError> {
        self.write_sector(image, track, sector, bytes, None)
    }

    /// Replaces a payload and optionally updates its recorded data mark.
    /// A sector without a payload can get one of the size its N gives.
    ///
    /// # Errors
    ///
    /// Rejects a missing, protected or differently sized sector.
    pub fn write_sector(
        &mut self,
        image_index: usize,
        track: usize,
        sector: usize,
        bytes: &[u8],
        deleted: Option<bool>,
    ) -> Result<(), UpdateError> {
        let image = self
            .images
            .get_mut(image_index)
            .ok_or(UpdateError::MissingSector)?;
        if image.write_protected {
            return Err(UpdateError::WriteProtected);
        }
        let sector = image
            .tracks
            .get_mut(track)
            .and_then(|sectors| sectors.get_mut(sector))
            .ok_or(UpdateError::MissingSector)?;
        // A payload that runs into the next track shares its bytes, so writing it
        // in place would change that track too.
        if sector.data.end > image.track_ends[track] {
            return Err(UpdateError::InvalidTrack);
        }
        if sector.data.is_empty() && bytes.len() == recorded_size(sector.id[3]) {
            let header = sector.data.start - SECTOR_HEADER_SIZE..sector.data.start;
            let mut written = self.source_bytes[header.clone()].to_vec();
            if let Some(deleted) = deleted {
                written[7] = if deleted { 0x10 } else { 0 };
            }
            // The status recorded why there was nothing to read.
            written[8] = 0;
            written[14..16].copy_from_slice(&(bytes.len() as u16).to_le_bytes());
            written.extend_from_slice(bytes);
            return self.splice(image_index, header, &written, None);
        }
        if bytes.len() != sector.data.len() {
            return Err(UpdateError::WrongLength {
                expected: sector.data.len(),
                actual: bytes.len(),
            });
        }
        self.source_bytes[sector.data.clone()].copy_from_slice(bytes);
        if let Some(deleted) = deleted {
            sector.deleted_mark = if deleted { 0x10 } else { 0 };
            sector.status = 0;
            self.source_bytes[sector.data.start - SECTOR_HEADER_SIZE + 7] = sector.deleted_mark;
            self.source_bytes[sector.data.start - SECTOR_HEADER_SIZE + 8] = sector.status;
        }
        Ok(())
    }

    /// Replaces one physical track and keeps other images byte-identical.
    ///
    /// # Errors
    ///
    /// Rejects a track without IDs, one outside the image, or a protected image.
    pub fn format_track(
        &mut self,
        image_index: usize,
        track: usize,
        ids: &[[u8; 4]],
        fill: u8,
    ) -> Result<(), UpdateError> {
        let image = self
            .images
            .get(image_index)
            .ok_or(UpdateError::InvalidTrack)?;
        let sectors = image.sectors(track).ok_or(UpdateError::InvalidTrack)?;
        if image.write_protected {
            return Err(UpdateError::WriteProtected);
        }
        let count = u16::try_from(ids.len()).map_err(|_| UpdateError::InvalidTrack)?;
        if count == 0 {
            return Err(UpdateError::InvalidTrack);
        }
        let mut formatted = Vec::new();
        for id in ids {
            let size = recorded_size(id[3]);
            formatted.extend(id);
            formatted.extend(count.to_le_bytes());
            formatted.extend([0; 8]);
            formatted.extend((size as u16).to_le_bytes());
            formatted.resize(formatted.len() + size, fill);
        }
        let existing = sectors.first().zip(sectors.last()).map_or(
            image.extent.end..image.extent.end,
            |(first, last)| {
                first.data.start - SECTOR_HEADER_SIZE..last.data.end.min(image.track_ends[track])
            },
        );
        self.splice(image_index, existing, &formatted, Some(track))
    }

    /// Replaces the bytes at `existing` and moves the tracks behind them.
    /// `moved` is the track that starts there from now on, if that changes.
    fn splice(
        &mut self,
        image_index: usize,
        existing: Range<usize>,
        replacement: &[u8],
        moved: Option<usize>,
    ) -> Result<(), UpdateError> {
        let image = &self.images[image_index];
        let new_size = u32::try_from(image.declared_size - existing.len() + replacement.len())
            .map_err(|_| UpdateError::InvalidTrack)?;
        let start = image.extent.start;
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&self.source_bytes[..existing.start]);
        bytes.extend_from_slice(replacement);
        bytes.extend_from_slice(&self.source_bytes[existing.end..]);
        bytes[start + 0x1c..start + 0x20].copy_from_slice(&new_size.to_le_bytes());
        for (index, &offset) in image.track_offsets[..image.track_count].iter().enumerate() {
            let offset = offset as usize;
            let field = start + 0x20 + index * 4;
            let new_offset = if moved == Some(index) {
                existing.start - start
            } else if offset != 0 && start + offset >= existing.end {
                offset - existing.len() + replacement.len()
            } else if offset == 0 && bytes[field..field + 4] != [0; 4] {
                // Clear an entry ignored at parse time so growth cannot revive it.
                0
            } else {
                continue;
            };
            bytes[field..field + 4].copy_from_slice(&(new_offset as u32).to_le_bytes());
        }
        *self = Self::parse(bytes).map_err(|_| UpdateError::InvalidTrack)?;
        Ok(())
    }
}

/// The payload bytes N stands for. As in Bubilator88Core, a larger N counts as 7.
fn recorded_size(n: u8) -> usize {
    128 << n.min(7)
}

/// Parses the image at the start of `remaining` and returns its declared size.
fn parse_next_image(
    remaining: &[u8],
    start: usize,
    image: usize,
) -> Result<(D88Image, usize), ParseError> {
    if remaining.len() < SHORT_HEADER_SIZE {
        return Err(ParseError::ImageHeader { image });
    }
    let declared = le_u32(remaining, 0x1c) as usize;
    if !(SHORT_HEADER_SIZE..=remaining.len()).contains(&declared) {
        return Err(ParseError::ImageSize { image, declared });
    }
    let parsed = parse_image(&remaining[..declared], remaining, start, image)?;
    Ok((parsed, declared))
}

/// `data` is the image's declared extent and `file` runs from the image start to
/// the end of the container.
fn parse_image(
    data: &[u8],
    file: &[u8],
    start: usize,
    image: usize,
) -> Result<D88Image, ParseError> {
    // A track beginning at 0x2a0 identifies the 160-entry table.
    let short = data.len() == SHORT_HEADER_SIZE
        || (0..SHORT_TRACK_COUNT)
            .any(|track| le_u32(data, 0x20 + track * 4) as usize == SHORT_HEADER_SIZE);
    let (header_size, track_count) = if short {
        (SHORT_HEADER_SIZE, SHORT_TRACK_COUNT)
    } else {
        (HEADER_SIZE, TRACK_COUNT)
    };
    if data.len() < header_size {
        return Err(ParseError::ImageHeader { image });
    }
    let mut track_offsets = [0; TRACK_COUNT];
    for (track, offset) in track_offsets[..track_count].iter_mut().enumerate() {
        let raw = le_u32(data, 0x20 + track * 4);
        // Some 2D images fill the unused entries with offsets at or past the
        // image end; like M88 (diskmgr.cpp IsValidHeader), treat those tracks
        // as unformatted.
        if raw as usize >= data.len() {
            continue;
        }
        if raw != 0 && (raw as usize) < header_size {
            return Err(ParseError::TrackOffset { image, track });
        }
        *offset = raw;
    }
    let mut ranges = Vec::new();
    for (track, &offset) in track_offsets.iter().enumerate() {
        if offset != 0 {
            ranges.push((offset as usize, track));
        }
    }
    ranges.sort_unstable();
    let mut tracks = std::array::from_fn(|_| Vec::new());
    let mut track_ends = [0; TRACK_COUNT];
    for (index, &(offset, track)) in ranges.iter().enumerate() {
        let end = ranges.get(index + 1).map_or(data.len(), |next| next.0);
        if end == offset {
            return Err(ParseError::TrackOffset { image, track });
        }
        tracks[track] = parse_track(&file[offset..], end - offset, start + offset);
        track_ends[track] = start + end;
    }
    Ok(D88Image {
        name: std::array::from_fn(|index| data[index]),
        reserved_bytes: std::array::from_fn(|index| data[17 + index]),
        write_protected: data[0x1a] == 0x10,
        disk_type: data[0x1b],
        declared_size: data.len(),
        track_offsets,
        tracks,
        track_ends,
        track_count,
        extent: start..start + data.len(),
    })
}

/// Reads sectors like Bubilator88Core's `D88Disk.parse`: a header must start
/// within the track's `length` bytes, while its payload may run on to the end of
/// the file (`tail` starts at the track). Whatever does not fit ends the track.
fn parse_track(tail: &[u8], length: usize, start: usize) -> Vec<Sector> {
    let mut position = 0;
    let mut sectors = Vec::new();
    // Some images pad the last track with junk too short for a header.
    while position + SECTOR_HEADER_SIZE <= length {
        let header = &tail[position..position + SECTOR_HEADER_SIZE];
        let size = usize::from(le_u16(header, 14));
        let payload = position + SECTOR_HEADER_SIZE;
        if size > tail.len() - payload {
            break;
        }
        let sector_count = le_u16(header, 4);
        sectors.push(Sector {
            id: std::array::from_fn(|index| header[index]),
            sector_count,
            density: header[6],
            deleted_mark: header[7],
            status: header[8],
            reserved_bytes: std::array::from_fn(|index| header[9 + index]),
            data: start + payload..start + payload + size,
        });
        position = payload + size;
        if sector_count != 0 && sectors.len() >= usize::from(sector_count) {
            break;
        }
    }
    sectors
}

fn le_u16(data: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([data[offset], data[offset + 1]])
}

fn le_u32(data: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(std::array::from_fn(|index| data[offset + index]))
}

// Persist the canonical bytes only. Rebuild sector offsets through the normal parser.
impl bincode::Encode for D88Container {
    fn encode<E: bincode::enc::Encoder>(
        &self,
        encoder: &mut E,
    ) -> Result<(), bincode::error::EncodeError> {
        self.bytes().encode(encoder)
    }
}

impl<Context> bincode::Decode<Context> for D88Container {
    fn decode<D: bincode::de::Decoder<Context = Context>>(
        decoder: &mut D,
    ) -> Result<Self, bincode::error::DecodeError> {
        Self::parse(Vec::decode(decoder)?)
            .map_err(|_| bincode::error::DecodeError::Other("invalid D88 state"))
    }
}

bincode::impl_borrow_decode!(D88Container);
