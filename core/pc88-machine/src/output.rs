//! Guest frame composition and timed PCM.

use std::sync::Arc;

use pc88_fdc::Media;
use pc88_video::{RasterMode, WIDTH};

use crate::bus::{Bus, SPECIAL_CONTROL};
use crate::{GuestTick, Machine, Monitor, RunError};

const HEIGHT: usize = 400;
const DIGITAL_COLORS: [u32; 8] = [
    0x000000, 0x0000ff, 0xff0000, 0xff00ff, 0x00ff00, 0x00ffff, 0xffff00, 0xffffff,
];

/// Beside color graphics, the palette changes only color 0 of the text, even
/// in analog mode.
fn text_colors(palette: [u32; 8]) -> [u32; 8] {
    let mut colors = DIGITAL_COLORS;
    colors[0] = palette[0];
    colors
}

/// Each bit of a nibble doubled into a byte, most significant first.
const DOUBLED_NIBBLE: [u8; 16] = {
    let mut table = [0; 16];
    let mut nibble = 0;
    while nibble < 16 {
        let mut bit = 0;
        while bit < 4 {
            if nibble & (8 >> bit) != 0 {
                table[nibble] |= 0xc0 >> (2 * bit);
            }
            bit += 1;
        }
        nibble += 1;
    }
    table
};

#[derive(bincode::Encode, bincode::Decode, Clone, Debug, Eq, PartialEq)]
pub struct Frame {
    pub guest_tick: GuestTick,
    pub width: usize,
    pub height: usize,
    /// Row-major XRGB8888 pixels: `0x00RRGGBB`.
    pub pixels: Vec<u32>,
}

impl Frame {
    /// Row-major RGB8 bytes, for image encoders and digests.
    pub fn to_rgb8(&self) -> Vec<u8> {
        self.pixels
            .iter()
            .flat_map(|pixel| {
                let [_, red, green, blue] = pixel.to_be_bytes();
                [red, green, blue]
            })
            .collect()
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PcmBlock {
    /// Tick of the first sample, or the starting tick for an empty block.
    pub start_tick: GuestTick,
    /// Left and right channels per stereo frame at 48 kHz.
    pub samples: Vec<[i16; 2]>,
}

pub use pc88_opna::PCM_RATE_HZ;

impl<M: Media> Machine<M> {
    pub fn latest_frame(&self) -> Option<&Frame> {
        self.bus.output.completed.as_deref()
    }

    /// Shares the completed frame without copying its pixels.
    pub fn share_frame(&self) -> Option<Arc<Frame>> {
        self.bus.output.completed.clone()
    }

    /// Rows that may differ from a completed frame on the same timeline.
    /// The caller must discard this hint across resets and state loads.
    pub fn frame_row_changes(&self, since: GuestTick) -> [bool; HEIGHT] {
        let mut changed = [true; HEIGHT];
        let doubled = self.bus.profile.monitor == Monitor::Khz15;
        for (y, cached) in self.bus.output.lines.iter().enumerate() {
            if let Some(line) = cached {
                changed[y] = line.since > since;
                if doubled && y % 2 == 0 && line.input.mode != Some(RasterMode::Mono400) {
                    changed[y + 1] = changed[y];
                }
            }
        }
        changed
    }

    pub fn frame_ticks(&self) -> u64 {
        self.bus.crtc.frame_ticks()
    }

    pub fn observe_frame(&self) -> Frame {
        if let Some(frame) = self.latest_frame() {
            return frame.clone();
        }
        let scale = if self.bus.profile.monitor == Monitor::Khz15 {
            2
        } else {
            1
        };
        let mut output = VideoOutput::default();
        for line in 0..HEIGHT / scale {
            output.capture_line(&self.bus, line, scale);
        }
        output.compose(&self.bus);
        Frame {
            guest_tick: self.tick(),
            width: WIDTH,
            height: HEIGHT,
            pixels: output.drawing,
        }
    }

    pub fn screen_text(&self) -> String {
        let bus = &self.bus;
        let text = bus.whole_text();
        let geometry = bus.crtc.geometry();
        let columns = usize::from(geometry.columns);
        let stride = columns + 2 * usize::from(geometry.attributes_per_row);
        let column_step = if bus.port30 & 1 == 0 { 2 } else { 1 };
        let mut decoded = VideoOutput::default();
        let mut output = String::new();
        for row in 0..usize::from(geometry.fetched_rows()) {
            decoded.load_attributes(bus, &text, row);
            let start = row * stride;
            let mut line = String::new();
            for column in (0..columns.min(decoded.attributes.len())).step_by(column_step) {
                let byte = text.get(start + column).copied().unwrap_or_default();
                let ch = if decoded.attributes[column] & 0x10 != 0 {
                    ' '
                } else {
                    match byte {
                        0x20..=0x7e => char::from(byte),
                        0xa1..=0xdf => {
                            char::from_u32(u32::from(byte) - 0xa1 + 0xff61).unwrap_or(' ')
                        }
                        _ => ' ',
                    }
                };
                line.push(ch);
            }
            output.push_str(line.trim_end_matches(' '));
            output.push('\n');
        }
        output
    }

    /// Advances one guest frame and collects PCM up to the same boundary.
    ///
    /// # Errors
    ///
    /// Reports time overflow or a failing bus cycle.
    pub fn run_frame_output(&mut self) -> Result<(&Frame, PcmBlock), RunError> {
        let mut pcm = PcmBlock {
            start_tick: self.tick(),
            samples: Vec::new(),
        };
        self.run_frames(1, |sample| {
            if pcm.samples.is_empty() {
                pcm.start_tick = sample.tick;
            }
            pcm.samples.push([sample.left, sample.right]);
        })?;
        Ok((self.latest_frame().ok_or(RunError::Clock)?, pcm))
    }
}

/// A text row as one scanline latched it. Lines share it while it is the same,
/// so that comparing them with the previous frame needs only the pointers.
#[derive(bincode::Encode, bincode::Decode, Debug, PartialEq, Eq)]
struct Cells {
    text: [u8; 80],
    attributes: [u8; 80],
}

/// Scanline state latched before composition. The font ROM is fixed for this output's lifetime.
#[derive(bincode::Encode, bincode::Decode, Debug, Clone, PartialEq, Eq)]
struct LineInput {
    palette: [u32; 8],
    background: u32,
    mode: Option<RasterMode>,
    wide: bool,
    color_text: bool,
    reverse_display: bool,
    block_cursor_mode: bool,
    cursor_column: Option<u8>,
    font_row: usize,
    first: bool,
    last: bool,
    text_len: usize,
    cells: Arc<Cells>,
}

#[derive(bincode::Encode, bincode::Decode, Debug)]
struct CachedLine {
    since: GuestTick,
    input: LineInput,
    planes: [[u8; WIDTH / 8]; 3],
}

impl LineInput {
    /// Whether both lines, given the same graphics, draw the same pixels.
    fn draws_same(&self, other: &Self) -> bool {
        // Only the lines and the cursor at a cell's edges depend on these.
        let edges =
            |first: bool, last: bool| (if first { 4 } else { 0 }) | if last { 8 } else { 0 };
        let changed = edges(self.first != other.first, self.last != other.last);
        let drawn = &self.cells.attributes[..self.text_len];
        let cursor = self.last != other.last && self.cursor_column.is_some();
        !cursor
            && drawn.iter().all(|attribute| attribute & changed == 0)
            && *self
                == Self {
                    first: self.first,
                    last: self.last,
                    ..other.clone()
                }
    }
}

impl CachedLine {
    /// With no text overlay, a palette change affects only lines that
    /// contain a pixel of the changed color. Test 64 pixels at a time.
    fn same_colors(&self, input: &LineInput) -> bool {
        if input.mode != Some(RasterMode::Color200 { plane_mask: 7 })
            || self.input.mode != input.mode
            || self.input.text_len != 0
            || input.text_len != 0
        {
            return false;
        }
        for (index, color) in input.palette.iter().enumerate() {
            if self.input.palette[index] == *color {
                continue;
            }
            // Complement planes whose bit in the color index is zero.
            let invert = |bit| if index & bit == 0 { u64::MAX } else { 0 };
            let (b, r, g) = (invert(1), invert(2), invert(4));
            let [blue, red, green] = self.planes.each_ref().map(|p| p.as_chunks::<8>().0);
            for i in 0..WIDTH / 64 {
                if (u64::from_ne_bytes(blue[i]) ^ b)
                    & (u64::from_ne_bytes(red[i]) ^ r)
                    & (u64::from_ne_bytes(green[i]) ^ g)
                    != 0
                {
                    return false;
                }
            }
        }
        true
    }

    fn shows(&self, planes: [&[u8; WIDTH / 8]; 3]) -> bool {
        self.planes.iter().zip(planes).all(|(old, new)| old == new)
    }
}

/// The colors of every two neighboring pixels, to look up a color line in half
/// the steps.
struct PixelPairs {
    palette: [u32; 8],
    colors: [[u32; 2]; 64],
}

impl PixelPairs {
    fn new(palette: [u32; 8]) -> Self {
        Self {
            palette,
            colors: std::array::from_fn(|pair| [palette[pair & 7], palette[pair >> 3]]),
        }
    }

    fn set_palette(&mut self, palette: [u32; 8]) {
        if self.palette != palette {
            *self = Self::new(palette);
        }
    }

    /// Pack the two plane bits of each adjacent pixel pair into bits 0
    /// and 3 of a byte. Combining three planes yields four pair indices.
    fn draw(&self, planes: [&[u8; WIDTH / 8]; 3], pixels: &mut [u32; WIDTH]) {
        const PAIRS: [u32; 256] = {
            let mut table = [0; 256];
            let mut byte = 0;
            while byte < 256 {
                let mut pair = 0;
                while pair < 4 {
                    let bits = (byte as u32 >> (6 - pair * 2)) & 3;
                    table[byte] |= ((bits >> 1) | ((bits & 1) << 3)) << (pair * 8);
                    pair += 1;
                }
                byte += 1;
            }
            table
        };
        let [blue, red, green] = planes;
        for (x, cell) in pixels.as_chunks_mut::<8>().0.iter_mut().enumerate() {
            let indices = PAIRS[usize::from(blue[x])]
                | PAIRS[usize::from(red[x])] << 1
                | PAIRS[usize::from(green[x])] << 2;
            for (pair, index) in cell
                .as_chunks_mut::<2>()
                .0
                .iter_mut()
                .zip(indices.to_le_bytes())
            {
                *pair = self.colors[usize::from(index & 63)];
            }
        }
    }
}

#[derive(bincode::Encode, bincode::Decode, Debug)]
pub(crate) struct VideoOutput {
    lines: Vec<Option<CachedLine>>,
    pending: Vec<Option<LineInput>>,
    drawing_tick: Option<GuestTick>,
    drawing: Vec<u32>,
    completed: Option<Arc<Frame>>,
    retired: Option<Arc<Frame>>,
    attributes: [u8; 80],
    last_attribute: u8,
    attribute_row: Option<usize>,
}

impl Default for VideoOutput {
    fn default() -> Self {
        Self {
            lines: Vec::new(),
            pending: Vec::new(),
            drawing_tick: None,
            drawing: Vec::new(),
            completed: None,
            retired: None,
            attributes: [0xe0; 80],
            last_attribute: 0xe0,
            attribute_row: None,
        }
    }
}

impl VideoOutput {
    pub(crate) fn capture<M: Media>(&mut self, bus: &Bus<M>) {
        let line = usize::from(bus.crtc.scanline());
        let scale = if bus.profile.monitor == Monitor::Khz15 {
            2
        } else {
            1
        };
        self.capture_line(bus, line, scale);
    }

    fn capture_line<M: Media>(&mut self, bus: &Bus<M>, line: usize, scale: usize) {
        let y = line * scale;
        if y >= HEIGHT {
            return;
        }
        let geometry = bus.crtc.geometry();
        let pitch = usize::from(geometry.scanlines_per_row);
        // A skip-line cell spans two display rows; glyphs fill only the first.
        let span = pitch * usize::from(geometry.rows_per_fetch());
        let row = line / span;
        let cell_line = line % span;
        let font_row = if cell_line < pitch {
            bus.font_row(cell_line)
        } else {
            usize::MAX
        };
        if self.attribute_row != Some(row) {
            self.load_attributes(bus, bus.shown_text(), row);
        }
        let mode = bus.raster_mode();
        let (palette, _) = bus.video.colors();
        let mut palette = palette.map(|color| xrgb(color.channels()));
        let mut background = xrgb(bus.background().channels());
        let text_visible = bus.text_visible();
        let mono_graphics = bus.port31 & 0x10 == 0;
        if mono_graphics {
            // Only analog mode lets the palette change the attributes' colors.
            if bus.port32 & 0x20 == 0 {
                palette = DIGITAL_COLORS;
            }
            if mode.is_none() {
                palette[0] = background;
            }
        } else {
            // Color graphics that are off leave black.
            background = 0;
            if mode.is_none() {
                palette = text_colors(palette);
            }
        }
        let columns = usize::from(geometry.columns);
        let wide = bus.port30 & 1 == 0;
        let color_text = bus.port30 & 2 == 0;
        let stride = columns + usize::from(geometry.attributes_per_row) * 2;
        let cursor = bus.crtc.cursor().filter(|_| !bus.crtc.cursor_blink_off());
        let mut reverse_display = bus.crtc.reverse_display();
        let block_cursor_mode = bus.crtc.cursor_mode() & 2 != 0;
        // Rows without data hold characters 0, which the reversal still fills.
        let text_row = bus.shown_text().get(row * stride..).unwrap_or_default();
        let text_len = if text_visible && !bus.text.is_empty() {
            columns.min(80)
        } else {
            0
        };
        let mut attributes = [0xe0; 80];
        let mut cursor = cursor.filter(|&(_, cy)| usize::from(cy) == row);
        if !mono_graphics {
            if text_visible {
                attributes = self.attributes;
            }
        } else if !bus.crtc_active() {
            // A stopped CRTC colors the graphics with 0, or white with
            // monochrome text.
            if color_text {
                attributes = [0; 80];
            }
            reverse_display = false;
            cursor = None;
        } else if bus.text.is_empty() {
            cursor = None;
        } else {
            // Port 53h hides the characters but not their attributes, and
            // these do not follow the reversal of the whole screen.
            attributes = self.attributes;
            reverse_display = false;
        }
        let mut cells = Cells {
            text: [0; 80],
            attributes,
        };
        let fetched = text_len.min(text_row.len());
        cells.text[..fetched].copy_from_slice(&text_row[..fetched]);
        if self.lines.is_empty() {
            self.lines.resize_with(HEIGHT, || None);
            self.pending.resize(HEIGHT, None);
        }
        let above = y.checked_sub(scale).and_then(|y| self.pending[y].as_ref());
        let shown = self.lines[y].as_ref().map(|line| &line.input);
        let cells = [above, shown]
            .into_iter()
            .flatten()
            .find(|input| *input.cells == cells)
            .map_or_else(|| Arc::new(cells), |input| input.cells.clone());
        let input = LineInput {
            palette,
            background,
            mode,
            wide,
            color_text,
            reverse_display,
            block_cursor_mode,
            cursor_column: cursor.map(|(cx, _)| cx),
            font_row,
            first: cell_line == 0,
            last: cell_line + 1 == span,
            text_len,
            cells,
        };
        self.pending[y] = Some(input);
    }

    // Like Bubilator88Core, sample GVRAM at frame start. Reading it during
    // scanout can capture a sprite between its erase and redraw operations.
    fn compose<M: Media>(&mut self, bus: &Bus<M>) {
        let mut pairs = PixelPairs::new([0; 8]);
        self.drawing.resize(WIDTH * HEIGHT, 0);
        let scale = if bus.profile.monitor == Monitor::Khz15 {
            2
        } else {
            1
        };
        for y in (0..self.pending.len()).step_by(scale) {
            if let Some(input) = self.pending[y].take() {
                if scale == 2 && input.mode == Some(RasterMode::Mono400) {
                    // The graphics have twice the lines of the monitor's text.
                    self.render_line(bus, y, 1, input.clone(), &mut pairs);
                    self.render_line(bus, y + 1, 1, input, &mut pairs);
                } else {
                    self.render_line(bus, y, scale, input, &mut pairs);
                }
            } else {
                self.drawing[y * WIDTH..(y + scale) * WIDTH].fill(0);
                self.lines[y..y + scale].fill_with(|| None);
            }
        }
    }

    fn render_line<M: Media>(
        &mut self,
        bus: &Bus<M>,
        y: usize,
        scale: usize,
        input: LineInput,
        pairs: &mut PixelPairs,
    ) {
        let LineInput {
            mode,
            palette,
            background,
            wide,
            color_text,
            reverse_display,
            block_cursor_mode,
            cursor_column,
            font_row,
            first,
            last,
            text_len,
            ref cells,
        } = input;
        let Cells { text, attributes } = &**cells;
        let mono = matches!(mode, Some(RasterMode::Mono200 { .. } | RasterMode::Mono400));
        let source_line = if mode == Some(RasterMode::Mono400) {
            y
        } else {
            y / 2
        };
        let planes = mode
            .and_then(|_| bus.video.plane_row(source_line % 200))
            .unwrap_or([&[0; WIDTH / 8]; 3]);
        // A palette-only change can leave the cached pixels valid. Compare
        // against the palette that actually produced them until they change.
        let source_changed = bus.video.row_changed(source_line % 200);
        if let Some(previous) = &self.lines[y]
            && (!source_changed || previous.shows(planes))
            && (previous.input == input || previous.same_colors(&input))
        {
            if self.drawing_tick.is_some_and(|tick| tick >= previous.since) {
                return;
            }
        } else {
            self.lines[y] = Some(CachedLine {
                since: bus.tick,
                input: input.clone(),
                planes: planes.map(|plane| *plane),
            });
        }
        // 200-line graphics and blank text rows repeat each line.
        if y % 2 == 1
            && let Some(above) = &self.lines[y - 1]
            && above.input.draws_same(&input)
            && above.shows(planes)
        {
            self.drawing
                .copy_within((y - 1) * WIDTH..y * WIDTH, y * WIDTH);
            return;
        }
        let font = bus.font();
        let text_palette = if matches!(mode, Some(RasterMode::Color200 { .. })) {
            text_colors(palette)
        } else {
            palette
        };
        let pixels = &mut self.drawing.as_chunks_mut::<WIDTH>().0[y];
        let mut raster = [0; WIDTH / 8];
        if let Some(RasterMode::Color200 { plane_mask }) = mode {
            let mut visible = planes;
            if plane_mask != 7 {
                for (index, plane) in visible.iter_mut().enumerate() {
                    if plane_mask & (1 << index) == 0 {
                        *plane = &[0; WIDTH / 8];
                    }
                }
            }
            pairs.set_palette(palette);
            pairs.draw(visible, pixels);
        } else {
            pixels.fill(background);
            if let Some(mode) = mode {
                bus.video.raster_cells(source_line, mode, &mut raster);
            }
        }
        let cells = pixels.as_chunks_mut::<8>().0.iter_mut();
        // Monochrome graphics use the attributes even when text is hidden.
        let columns = if mono || text_len != 0 { WIDTH / 8 } else { 0 };
        for (column, (cell, source)) in cells.zip(raster).take(columns).enumerate() {
            let x = if wide { column & !1 } else { column };
            let attr = attributes[x];
            let cursor_here = cursor_column.is_some_and(|cx| usize::from(cx) == x);
            let block_cursor = cursor_here && block_cursor_mode;
            let reverse = (attr & 1 != 0) ^ reverse_display ^ block_cursor;
            let color = usize::from(attr >> 5);
            if mono {
                let ink = palette[color];
                for (pixel, value) in cell.iter_mut().zip(source.to_le_bytes()) {
                    if (value != 0) ^ reverse {
                        *pixel = ink;
                    }
                }
            }
            if x >= text_len {
                continue;
            }
            let code = text[x];
            let mut bits = if font_row >= 8 || attr & 2 != 0 {
                0
            } else if attr & 0x10 != 0 {
                semigraphics(code, font_row)
            } else {
                font[usize::from(code) * 8 + font_row]
            };
            if (first && attr & 4 != 0) || (last && (attr & 8 != 0 || cursor_here && !block_cursor))
            {
                bits = 0xff;
            }
            if reverse && !mono {
                bits = !bits;
            }
            if bits == 0 {
                continue;
            }
            if wide {
                // A double-width cell shows one half of the glyph, each dot twice.
                let half = if column & 1 == 0 {
                    bits >> 4
                } else {
                    bits & 0x0f
                };
                bits = DOUBLED_NIBBLE[usize::from(half)];
            }
            let color = if color_text { color } else { 7 };
            let ink = if mono && (reverse || color == 0) {
                background
            } else {
                text_palette[color]
            };
            for (index, pixel) in cell.iter_mut().enumerate() {
                if bits & (0x80 >> index) != 0 {
                    *pixel = ink;
                }
            }
        }
        for destination in y + 1..y + scale {
            self.lines[destination] = None;
            self.drawing
                .copy_within(y * WIDTH..(y + 1) * WIDTH, destination * WIDTH);
        }
    }

    fn load_attributes<M: Media>(&mut self, bus: &Bus<M>, text: &[u8], row: usize) {
        self.attribute_row = Some(row);
        let geometry = bus.crtc.geometry();
        let columns = usize::from(geometry.columns);
        let bytes = 2 * usize::from(geometry.attributes_per_row);
        let start = row * (columns + bytes) + columns;
        // What was not fetched reads as 0.
        let mut fetched = [0; 40];
        let source = text.get(start..).unwrap_or_default();
        let available = source.len().min(bytes);
        fetched[..available].copy_from_slice(&source[..available]);
        let pairs = fetched[..bytes].as_chunks::<2>().0.iter().filter(|pair| {
            (bus.port30 & 1 != 0 || pair[0] & 1 == 0) && pair[0] & 0x7f != SPECIAL_CONTROL
        });
        let mut positions = [false; 128];
        for pair in pairs.clone() {
            positions[usize::from(pair[0] & 0x7f)] = true;
        }
        if let Some(first) = positions.iter().position(|&marked| marked) {
            positions[first] = false;
            positions[0] = true;
        }
        let mut values = pairs.map(|pair| pair[1]);
        if row == 0 || bytes == 0 {
            self.last_attribute = 0xe0;
        }
        self.last_attribute &= !0x0c;
        for (index, attribute) in self.attributes.iter_mut().enumerate() {
            if positions[index]
                && let Some(value) = values.next()
            {
                self.last_attribute = decode_attribute(
                    self.last_attribute,
                    value,
                    geometry.display_mode & 2 != 0,
                    bus.crtc.blink_off(),
                );
            }
            *attribute = self.last_attribute;
        }
    }

    pub(crate) fn finish<M: Media>(&mut self, bus: &Bus<M>) {
        let tick = bus.tick;
        self.compose(bus);
        self.drawing_tick = None;
        let frame = Arc::new(Frame {
            guest_tick: tick,
            width: WIDTH,
            height: HEIGHT,
            pixels: std::mem::take(&mut self.drawing),
        });
        if let Some(previous) = self.completed.replace(frame) {
            match Arc::try_unwrap(previous) {
                Ok(frame) => {
                    self.retired = None;
                    self.drawing_tick = Some(frame.guest_tick);
                    self.drawing = frame.pixels;
                }
                Err(shared) => {
                    // Keep one retired frame so the desktop can release it before reuse.
                    if let Some(frame) = self.retired.replace(shared).and_then(Arc::into_inner) {
                        self.drawing_tick = Some(frame.guest_tick);
                        self.drawing = frame.pixels;
                    }
                }
            }
        }
        self.attribute_row = None;
    }
}

/// Packs RGB channels as `0x00RRGGBB`.
const fn xrgb([red, green, blue]: [u8; 3]) -> u32 {
    u32::from_be_bytes([0, red, green, blue])
}

fn decode_attribute(previous: u8, raw: u8, color: bool, blink_off: bool) -> u8 {
    if color && raw & 8 != 0 {
        return (previous & 0x0f) | (raw & 0xf0);
    }
    let ink = if color {
        previous & 0xf0
    } else {
        0xe0 | ((raw & 0x80) >> 3)
    };
    let hidden = raw & 1 != 0 || blink_off && raw & 2 != 0;
    ink | ((raw & 0x34) >> 2) | (u8::from(hidden) << 1)
}

fn semigraphics(code: u8, row: usize) -> u8 {
    let left = if code & (1 << (row / 2)) != 0 {
        0xf0
    } else {
        0
    };
    let right = if code & (0x10 << (row / 2)) != 0 {
        0x0f
    } else {
        0
    };
    left | right
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packed_pairs_match_individual_plane_bits() {
        let pairs = PixelPairs::new(DIGITAL_COLORS);
        let mut pixels = [0; WIDTH];
        for seed in 0..=u8::MAX {
            let blue = [seed; WIDTH / 8];
            let red = [seed.rotate_left(2); WIDTH / 8];
            let green = [seed.rotate_left(4); WIDTH / 8];
            pairs.draw([&blue, &red, &green], &mut pixels);
            for (x, pixel) in pixels.iter().enumerate() {
                let bit = |plane: &[u8]| usize::from((plane[x / 8] >> (7 - x % 8)) & 1);
                let color = bit(&blue) | bit(&red) << 1 | bit(&green) << 2;
                assert_eq!(*pixel, DIGITAL_COLORS[color], "byte {seed:02x}, pixel {x}");
            }
        }
    }

    #[test]
    fn a_line_repeats_unless_the_edge_of_its_cells_is_drawn() {
        let line = |attribute, cursor_column, first, last| LineInput {
            palette: [0; 8],
            background: 0,
            mode: None,
            wide: false,
            color_text: true,
            reverse_display: false,
            block_cursor_mode: false,
            cursor_column,
            font_row: 0,
            first,
            last,
            text_len: 80,
            cells: Arc::new(Cells {
                text: [0; 80],
                attributes: [attribute; 80],
            }),
        };
        let repeats = |attribute, cursor, [first, last]: [bool; 2]| {
            line(attribute, cursor, first, last).draws_same(&line(attribute, cursor, false, false))
        };
        const UPPER: [bool; 2] = [true, false];
        const LOWER: [bool; 2] = [false, true];

        assert!(repeats(0xe0, None, UPPER) && repeats(0xe0, None, LOWER));
        assert!(!repeats(0xe4, None, UPPER) && repeats(0xe4, None, LOWER));
        assert!(repeats(0xe8, None, UPPER) && !repeats(0xe8, None, LOWER));
        assert!(repeats(0xe0, Some(3), UPPER) && !repeats(0xe0, Some(3), LOWER));
        assert!(!line(0xe0, None, false, false).draws_same(&line(0xe1, None, false, false)));
    }
}
