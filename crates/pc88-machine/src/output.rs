//! Guest frame composition and timed PCM.

use std::sync::Arc;

use pc88_fdc::Media;
use pc88_video::{RasterMode, WIDTH};

use crate::bus::Bus;
use crate::{GuestTick, Machine, Monitor, RunError};

const HEIGHT: usize = 400;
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
        let geometry = bus.crtc.geometry();
        let columns = usize::from(geometry.columns);
        let stride = columns + 2 * usize::from(geometry.attributes_per_row);
        let column_step = if bus.port30 & 1 == 0 { 2 } else { 1 };
        let mut decoded = VideoOutput::default();
        let mut output = String::new();
        for row in 0..usize::from(geometry.fetched_rows()) {
            decoded.load_attributes(bus, row);
            let start = row * stride;
            let mut line = String::new();
            for column in (0..columns.min(decoded.attributes.len())).step_by(column_step) {
                let byte = bus.text.get(start + column).copied().unwrap_or_default();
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

/// Scanline state latched before composition. The font ROM is fixed for this output's lifetime.
#[derive(bincode::Encode, bincode::Decode, Debug, Clone, Copy, PartialEq, Eq)]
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
    text: [u8; 80],
    attributes: [u8; 80],
}

#[derive(bincode::Encode, bincode::Decode, Debug)]
struct CachedLine {
    since: GuestTick,
    input: LineInput,
    planes: [[u8; WIDTH / 8]; 3],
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
            self.load_attributes(bus, row);
        }
        let mode = bus.raster_mode();
        let (palette, background) = bus.video.colors();
        let palette = palette.map(|color| xrgb(color.channels()));
        let background = xrgb(background.channels());
        let text_visible = bus.text_visible();
        let columns = usize::from(geometry.columns);
        let wide = bus.port30 & 1 == 0;
        let color_text = bus.port30 & 2 == 0;
        let draws_text = text_visible && geometry.display_mode & 7 != 3;
        let stride = columns + usize::from(geometry.attributes_per_row) * 2;
        let cursor = bus.crtc.cursor().filter(|_| !bus.crtc.cursor_blink_off());
        let reverse_display = bus.crtc.reverse_display();
        let block_cursor_mode = bus.crtc.cursor_mode() & 2 != 0;
        let text_row = bus.text.get(row * stride..).unwrap_or_default();
        let text_len = if draws_text {
            columns.min(text_row.len()).min(80)
        } else {
            0
        };
        let mut text = [0; 80];
        text[..text_len].copy_from_slice(&text_row[..text_len]);
        let input = LineInput {
            palette,
            background,
            mode,
            wide,
            color_text,
            reverse_display,
            block_cursor_mode,
            cursor_column: cursor
                .filter(|&(_, cy)| usize::from(cy) == row)
                .map(|(cx, _)| cx),
            font_row,
            first: cell_line == 0,
            last: cell_line + 1 == span,
            text_len,
            text,
            attributes: if text_visible {
                self.attributes
            } else {
                [0xe0; 80]
            },
        };
        if self.lines.is_empty() {
            self.lines.resize_with(HEIGHT, || None);
            self.pending.resize(HEIGHT, None);
        }
        self.pending[y] = Some(input);
    }

    // Like Bubilator88Core, sample GVRAM at frame start. Reading it during
    // scanout can capture a sprite between its erase and redraw operations.
    fn compose<M: Media>(&mut self, bus: &Bus<M>) {
        self.drawing.resize(WIDTH * HEIGHT, 0);
        let scale = if bus.profile.monitor == Monitor::Khz15 {
            2
        } else {
            1
        };
        for y in (0..self.pending.len()).step_by(scale) {
            if let Some(input) = self.pending[y].take() {
                self.render_line(bus, y, scale, input);
            } else {
                self.drawing[y * WIDTH..(y + scale) * WIDTH].fill(0);
                self.lines[y] = None;
            }
        }
    }

    fn render_line<M: Media>(&mut self, bus: &Bus<M>, y: usize, scale: usize, input: LineInput) {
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
            ..
        } = input;
        let mono = matches!(mode, Some(RasterMode::Mono200 { .. } | RasterMode::Mono400));
        let source_line = if mode == Some(RasterMode::Mono400) {
            y
        } else {
            y / 2
        };
        let planes = mode
            .and_then(|_| bus.video.plane_row(source_line % 200))
            .unwrap_or([[0; WIDTH / 8]; 3]);
        if let Some(previous) = &self.lines[y]
            && previous.input == input
            && previous.planes == planes
        {
            if self.drawing_tick.is_some_and(|tick| tick >= previous.since) {
                return;
            }
        } else {
            self.lines[y] = Some(CachedLine {
                since: bus.tick,
                input,
                planes,
            });
        }
        let font = bus.font();
        let pixels = &mut self.drawing.as_chunks_mut::<WIDTH>().0[y];
        let mut raster = [0; WIDTH];
        let graphics =
            mode.is_some_and(|mode| bus.video.raster_into(source_line, mode, &mut raster));
        if !graphics || mono {
            pixels.fill(background);
        }
        let cells = pixels.as_chunks_mut::<8>().0.iter_mut();
        for (column, (cell, source)) in cells.zip(raster.as_chunks::<8>().0).enumerate() {
            let x = if wide { column & !1 } else { column };
            let attr = input.attributes[x];
            let cursor_here = cursor_column.is_some_and(|cx| usize::from(cx) == x);
            let block_cursor = cursor_here && block_cursor_mode;
            let reverse = (attr & 1 != 0) ^ reverse_display ^ block_cursor;
            let ink = palette[if color_text {
                usize::from(attr >> 5)
            } else {
                7
            }];
            if graphics {
                // Color graphics overwrite every pixel.
                if mono {
                    for (pixel, &value) in cell.iter_mut().zip(source) {
                        if (value != 0) ^ reverse {
                            *pixel = ink;
                        }
                    }
                } else {
                    for (pixel, &value) in cell.iter_mut().zip(source) {
                        *pixel = palette[usize::from(value & 7)];
                    }
                }
            }
            if x >= text_len {
                continue;
            }
            let code = input.text[x];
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
            let ink = if reverse && mono { background } else { ink };
            for (index, pixel) in cell.iter_mut().enumerate() {
                if bits & (0x80 >> index) != 0 {
                    *pixel = ink;
                }
            }
        }
        for destination in y + 1..y + scale {
            self.drawing
                .copy_within(y * WIDTH..(y + 1) * WIDTH, destination * WIDTH);
        }
    }

    fn load_attributes<M: Media>(&mut self, bus: &Bus<M>, row: usize) {
        self.attribute_row = Some(row);
        let geometry = bus.crtc.geometry();
        let columns = usize::from(geometry.columns);
        let bytes = 2 * usize::from(geometry.attributes_per_row);
        let start = row * (columns + bytes) + columns;
        let pairs = bus
            .text
            .get(start..start + bytes)
            .unwrap_or_default()
            .as_chunks::<2>()
            .0
            .iter()
            .filter(|pair| bus.port30 & 1 != 0 || pair[0] & 1 == 0);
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
