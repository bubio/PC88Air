//! Planar graphics memory, palette and scanline snapshots.

pub const WIDTH: usize = 640;
pub const PLANE_SIZE: usize = 16 * 1024;
const BYTES_PER_LINE: usize = WIDTH / 8;
const EXPANDED_BYTES: [u64; 256] = {
    let mut expanded = [0; 256];
    let mut value = 0;
    while value < expanded.len() {
        let mut pixel = 0;
        while pixel < 8 {
            let bit = ((value >> (7 - pixel)) & 1) as u64;
            expanded[value] |= bit << (8 * pixel);
            pixel += 1;
        }
        value += 1;
    }
    expanded
};

#[derive(bincode::Encode, bincode::Decode, Clone, Copy, Debug, Eq, PartialEq)]
pub enum Plane {
    Blue,
    Red,
    Green,
}

#[derive(bincode::Encode, bincode::Decode, Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Rgb {
    pub red: u8,
    pub green: u8,
    pub blue: u8,
}

impl Rgb {
    fn digital(bits: u8) -> Self {
        Self {
            red: if bits & 2 != 0 { 7 } else { 0 },
            green: if bits & 4 != 0 { 7 } else { 0 },
            blue: if bits & 1 != 0 { 7 } else { 0 },
        }
    }

    /// Expands each guest palette component to an 8-bit channel.
    pub fn channels(self) -> [u8; 3] {
        [self.red, self.green, self.blue].map(|value| (u16::from(value & 7) * 255 / 7) as u8)
    }
}

/// A graphics source row before text attributes and host scaling.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RasterLine {
    pub graphics: [u8; WIDTH],
    pub palette: [Rgb; 8],
    pub background: Rgb,
}

#[derive(bincode::Encode, bincode::Decode, Clone, Copy, Debug, Eq, PartialEq)]
pub enum RasterMode {
    Color200 { plane_mask: u8 },
    Mono200 { plane_mask: u8 },
    Mono400,
}

/// Which blocks of the planes changed since the last frame was drawn. It only
/// saves comparisons, so a restored state counts everything as changed.
#[derive(Debug)]
struct Changes([bool; PLANE_SIZE / Self::BLOCK]);

impl Changes {
    const BLOCK: usize = 128;

    const fn everywhere() -> Self {
        Self([true; PLANE_SIZE / Self::BLOCK])
    }

    fn mark(&mut self, offset: usize) {
        self.0[offset / Self::BLOCK] = true;
    }
}

impl bincode::Encode for Changes {
    fn encode<E: bincode::enc::Encoder>(
        &self,
        _: &mut E,
    ) -> Result<(), bincode::error::EncodeError> {
        Ok(())
    }
}

impl<Context> bincode::Decode<Context> for Changes {
    fn decode<D: bincode::de::Decoder<Context = Context>>(
        _: &mut D,
    ) -> Result<Self, bincode::error::DecodeError> {
        Ok(Self::everywhere())
    }
}

bincode::impl_borrow_decode!(Changes);

/// All three memory planes and their register-visible ALU state.
#[derive(bincode::Encode, bincode::Decode, Debug)]
pub struct Video {
    planes: Box<[[u8; PLANE_SIZE]; 3]>,
    latch: [u8; 3],
    palette: [Rgb; 8],
    background: Rgb,
    changes: Changes,
}

impl Default for Video {
    fn default() -> Self {
        Self {
            planes: Box::new([[0; PLANE_SIZE]; 3]),
            latch: [0; 3],
            palette: std::array::from_fn(|index| Rgb::digital(index as u8)),
            background: Rgb::default(),
            changes: Changes::everywhere(),
        }
    }
}

impl Video {
    pub fn preserve_planes_from(&mut self, previous: &mut Self) {
        std::mem::swap(&mut self.planes, &mut previous.planes);
        self.changes = Changes::everywhere();
        previous.changes = Changes::everywhere();
    }

    /// Starts over with no row changed.
    pub fn clear_changes(&mut self) {
        self.changes = Changes([false; _]);
    }

    /// Whether a byte near this 80-byte row changed since `clear_changes`.
    pub fn row_changed(&self, row: usize) -> bool {
        let start = row * BYTES_PER_LINE;
        let end = start + BYTES_PER_LINE - 1;
        self.changes.0[start / Changes::BLOCK] || self.changes.0[end / Changes::BLOCK]
    }

    pub fn read_plane(&self, plane: Plane, offset: usize) -> Option<u8> {
        self.planes[plane as usize].get(offset).copied()
    }

    pub fn write_plane(&mut self, plane: Plane, offset: usize, value: u8) -> bool {
        let Some(dest) = self.planes[plane as usize].get_mut(offset) else {
            return false;
        };
        *dest = value;
        self.changes.mark(offset);
        true
    }

    /// Latches all planes and compares each pixel with the selected color.
    pub fn read_alu(&mut self, offset: usize, compare_color: u8) -> Option<u8> {
        if offset >= PLANE_SIZE {
            return None;
        }
        self.latch = self.planes.each_ref().map(|plane| plane[offset]);
        Some(Self::compare_planes(self.latch, compare_color))
    }

    /// Reads the ALU comparison without changing the video latches.
    pub fn peek_alu(&self, offset: usize, compare_color: u8) -> Option<u8> {
        if offset >= PLANE_SIZE {
            return None;
        }
        let lanes = self.planes.each_ref().map(|plane| plane[offset]);
        Some(Self::compare_planes(lanes, compare_color))
    }

    fn compare_planes(lanes: [u8; 3], compare_color: u8) -> u8 {
        let mut matching = 0xff;
        for (plane, byte) in lanes.into_iter().enumerate() {
            matching &= if compare_color & (1 << plane) != 0 {
                byte
            } else {
                !byte
            };
        }
        matching
    }

    /// Applies the ALU register operations or writes the latched data.
    pub fn write_alu(&mut self, offset: usize, value: u8, control1: u8, control2: u8) -> bool {
        if offset >= PLANE_SIZE {
            return false;
        }
        self.changes.mark(offset);
        match control2 & 0x30 {
            0x00 => {
                for (index, plane) in self.planes.iter_mut().enumerate() {
                    let byte = &mut plane[offset];
                    match (control1 >> index) & 0x11 {
                        0x00 => *byte &= !value,
                        0x01 => *byte |= value,
                        0x10 => *byte ^= value,
                        _ => {}
                    }
                }
            }
            0x10 => {
                for (plane, value) in self.planes.iter_mut().zip(self.latch) {
                    plane[offset] = value;
                }
            }
            0x20 => self.planes[0][offset] = self.latch[1],
            _ => self.planes[1][offset] = self.latch[0],
        }
        true
    }

    /// Port 52h: blue, red and green are bits 4 to 6. In analog mode, the
    /// background is set through port 54h instead.
    pub fn write_background(&mut self, value: u8, analog: bool) {
        if !analog {
            self.background = Rgb::digital(value >> 4);
        }
    }

    pub fn colors(&self) -> ([Rgb; 8], Rgb) {
        (self.palette, self.background)
    }

    pub fn write_palette(&mut self, index: usize, value: u8, analog: bool) {
        let Some(color) = self.palette.get_mut(index) else {
            return;
        };
        if !analog {
            *color = Rgb::digital(value);
            return;
        }
        let color = if index == 0 && value & 0x80 != 0 {
            &mut self.background
        } else {
            color
        };
        if value & 0x40 != 0 {
            color.green = value & 7;
        } else {
            color.blue = value & 7;
            color.red = (value >> 3) & 7;
        }
    }

    /// Captures the graphics and the palette visible at this guest scanline.
    pub fn raster_line(&self, line: usize, mode: RasterMode) -> Option<RasterLine> {
        let mut graphics = [0; WIDTH];
        self.raster_into(line, mode, &mut graphics)
            .then_some(RasterLine {
                graphics,
                palette: self.palette,
                background: self.background,
            })
    }

    /// Writes each pixel's plane bits for this guest scanline into `pixels`.
    /// Returns false, leaving `pixels` untouched, past the mode's last line.
    pub fn raster_into(&self, line: usize, mode: RasterMode, pixels: &mut [u8; WIDTH]) -> bool {
        let mut cells = [0; BYTES_PER_LINE];
        if !self.raster_cells(line, mode, &mut cells) {
            return false;
        }
        for (pixels, word) in pixels.as_chunks_mut::<8>().0.iter_mut().zip(cells) {
            *pixels = word.to_le_bytes();
        }
        true
    }

    /// Like `raster_into`, with eight pixels in each word, the first in its
    /// lowest byte. Expects `cells` to be zero.
    pub fn raster_cells(
        &self,
        line: usize,
        mode: RasterMode,
        cells: &mut [u64; BYTES_PER_LINE],
    ) -> bool {
        let (source_line, plane_mask) = match mode {
            RasterMode::Color200 { plane_mask } | RasterMode::Mono200 { plane_mask }
                if line < 200 =>
            {
                (line, plane_mask)
            }
            RasterMode::Mono400 if line < 400 => (line % 200, 1 << (line / 200)),
            _ => return false,
        };
        let start = source_line * BYTES_PER_LINE;
        for (index, plane) in self.planes.iter().enumerate() {
            if plane_mask & (1 << index) == 0 {
                continue;
            }
            let shift = if matches!(mode, RasterMode::Color200 { .. }) {
                index
            } else {
                0
            };
            // Each byte of the word holds one pixel's plane bits.
            for (pixels, &byte) in cells.iter_mut().zip(&plane[start..start + BYTES_PER_LINE]) {
                *pixels |= EXPANDED_BYTES[usize::from(byte)] << shift;
            }
        }
        true
    }

    /// Packed source bytes for comparing a scanline before expanding it.
    pub fn plane_row(&self, row: usize) -> Option<[&[u8; BYTES_PER_LINE]; 3]> {
        if row >= 200 {
            return None;
        }
        Some(std::array::from_fn(|i| {
            &self.planes[i].as_chunks::<BYTES_PER_LINE>().0[row]
        }))
    }
}
