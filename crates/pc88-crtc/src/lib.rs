//! Text display controller and beam timing.

use std::num::NonZeroU64;

/// The hardware monitor setting at reset.
#[derive(bincode::Encode, bincode::Decode, Clone, Copy, Debug, Eq, PartialEq)]
pub enum Monitor {
    Khz15,
    Khz24,
}

impl Monitor {
    fn horizontal_rate(self) -> (u64, u64) {
        match self {
            Self::Khz15 => (15_980, 1),
            Self::Khz24 => (24_860 * 56_423, 56_500),
        }
    }
}

#[derive(bincode::Encode, bincode::Decode, Clone, Copy, Debug)]
enum Timing {
    Fixed(NonZeroU64),
    Monitor(NonZeroU64),
}

/// The programmed text geometry and row attributes.
#[derive(bincode::Encode, bincode::Decode, Clone, Copy, Debug, Eq, PartialEq)]
pub struct Geometry {
    pub columns: u8,
    pub rows: u8,
    pub scanlines_per_row: u8,
    pub retrace_rows: u8,
    pub skip_line: bool,
    pub display_mode: u8,
    pub attributes_per_row: u8,
}

impl Geometry {
    pub fn active_scanlines(self) -> u16 {
        u16::from(self.rows) * u16::from(self.scanlines_per_row)
    }

    /// Displayed rows that share one fetched text row.
    ///
    /// The skip-line bit shows each fetched row over two display rows,
    /// leaving the second without glyphs, so the DMA fetches half the rows.
    pub const fn rows_per_fetch(self) -> u16 {
        if self.skip_line { 2 } else { 1 }
    }

    /// Bytes the DMA fetches for one text row: characters, then attributes.
    pub fn bytes_per_row(self) -> usize {
        usize::from(self.columns) + 2 * usize::from(self.attributes_per_row)
    }

    /// Text rows the DMA fetches for one frame.
    pub const fn fetched_rows(self) -> u16 {
        (self.rows as u16).div_ceil(self.rows_per_fetch())
    }

    /// The most bytes the DMA fetches for one frame. As in Bubilator88Core,
    /// the skip-line bit does not lower it.
    pub fn bytes_per_frame(self) -> usize {
        usize::from(self.rows) * self.bytes_per_row()
    }

    pub fn total_scanlines(self) -> u16 {
        (u16::from(self.rows) + u16::from(self.retrace_rows)) * u16::from(self.scanlines_per_row)
    }
}

/// An event at a guest beam boundary.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Event {
    FrameStart,
    VerticalRetrace,
    TextRow(u8),
}

/// Text display command registers and the current beam position.
#[derive(bincode::Encode, bincode::Decode, Debug)]
pub struct Crtc {
    geometry: Geometry,
    monitor: Monitor,
    timing: Timing,
    frame_ticks: u64,
    line_ticks: u64,
    line_fraction: u64,
    ticks_in_scanline: u64,
    scanline: u16,
    vertical_retrace: bool,
    display_enabled: bool,
    reverse_display: bool,
    underrun: bool,
    interrupt_mask: u8,
    cursor_mode: u8,
    cursor_enabled: bool,
    cursor: Option<(u8, u8)>,
    blink_period: u16,
    blink_count: u16,
    blink_off: bool,
    cursor_blink_off: bool,
    command: u8,
    parameter_count: usize,
    parameters: [u8; 5],
}

impl Crtc {
    /// Starts at line zero with monitor-specific reset geometry.
    pub fn new(monitor: Monitor, ticks_per_scanline: NonZeroU64) -> Self {
        Self::with_timing(monitor, Timing::Fixed(ticks_per_scanline))
    }

    /// Distributes the monitor's rounded frame period over its scanlines.
    pub fn from_monitor_clock(monitor: Monitor, guest_hz: NonZeroU64) -> Self {
        Self::with_timing(monitor, Timing::Monitor(guest_hz))
    }

    fn with_timing(monitor: Monitor, timing: Timing) -> Self {
        let (scanlines_per_row, retrace_rows) = match monitor {
            Monitor::Khz15 => (8, 7),
            Monitor::Khz24 => (16, 3),
        };
        let mut crtc = Self {
            geometry: Geometry {
                columns: 80,
                rows: 25,
                scanlines_per_row,
                retrace_rows,
                skip_line: false,
                display_mode: 0,
                attributes_per_row: 20,
            },
            monitor,
            timing,
            frame_ticks: 0,
            line_ticks: 0,
            line_fraction: 0,
            ticks_in_scanline: 0,
            scanline: 0,
            vertical_retrace: false,
            display_enabled: false,
            reverse_display: false,
            underrun: false,
            interrupt_mask: 0,
            cursor_mode: 0,
            cursor_enabled: false,
            cursor: None,
            blink_period: 24,
            blink_count: 0,
            blink_off: false,
            cursor_blink_off: false,
            command: 0xe0,
            parameter_count: 0,
            parameters: [0; 5],
        };
        crtc.refresh_frame_timing();
        crtc.schedule_scanline();
        crtc
    }

    pub fn reset(&mut self) {
        *self = Self::with_timing(self.monitor, self.timing);
    }

    pub const fn geometry(&self) -> Geometry {
        self.geometry
    }

    pub const fn scanline(&self) -> u16 {
        self.scanline
    }

    pub const fn vertical_retrace(&self) -> bool {
        self.vertical_retrace
    }

    pub const fn reverse_display(&self) -> bool {
        self.reverse_display
    }

    pub const fn cursor(&self) -> Option<(u8, u8)> {
        self.cursor
    }

    pub const fn cursor_mode(&self) -> u8 {
        self.cursor_mode
    }

    pub const fn blink_off(&self) -> bool {
        self.blink_off
    }

    pub const fn cursor_blink_off(&self) -> bool {
        self.cursor_blink_off
    }

    pub const fn interrupt_mask(&self) -> u8 {
        self.interrupt_mask
    }

    pub const fn ticks_until_scanline(&self) -> u64 {
        self.line_ticks - self.ticks_in_scanline
    }

    /// A lower bound of the time until the next frame, unless the geometry
    /// changes first.
    pub fn min_ticks_until_frame(&self) -> u64 {
        let lines = self.geometry.total_scanlines();
        let more = u64::from(lines.saturating_sub(1).saturating_sub(self.scanline));
        // Each line takes the quotient or one tick more.
        self.ticks_until_scanline() + more * (self.frame_ticks / u64::from(lines))
    }

    pub const fn frame_ticks(&self) -> u64 {
        self.frame_ticks
    }

    fn refresh_frame_timing(&mut self) {
        let lines = u64::from(self.geometry.total_scanlines());
        self.frame_ticks = match self.timing {
            Timing::Fixed(ticks) => lines.saturating_mul(ticks.get()),
            Timing::Monitor(guest_hz) => {
                let (numerator, denominator) = self.monitor.horizontal_rate();
                let period = u128::from(guest_hz.get()) * u128::from(lines * denominator);
                let rounded = (period + u128::from(numerator / 2)) / u128::from(numerator);
                u64::try_from(rounded).unwrap_or(u64::MAX).max(lines)
            }
        };
        self.line_fraction = lines - 1;
    }

    fn schedule_scanline(&mut self) {
        self.line_ticks = match self.timing {
            Timing::Fixed(ticks) => ticks.get(),
            Timing::Monitor(_) => {
                let lines = u64::from(self.geometry.total_scanlines());
                let ticks = self.frame_ticks / lines;
                self.line_fraction += self.frame_ticks % lines;
                let carry = u64::from(self.line_fraction >= lines);
                self.line_fraction -= carry * lines;
                ticks + carry
            }
        };
    }

    pub const fn read_status(&self) -> u8 {
        if self.underrun {
            0x08
        } else if self.display_enabled {
            0x10
        } else {
            0
        }
    }

    pub const fn read_parameter(&self) -> u8 {
        0
    }

    pub fn set_underrun(&mut self, underrun: bool) {
        self.underrun = underrun;
    }

    /// Writes the command port and starts any parameter sequence.
    pub fn write_command(&mut self, value: u8) {
        self.command = value & 0xe0;
        self.parameter_count = 0;
        match self.command {
            0x00 => {
                self.display_enabled = false;
                self.underrun = false;
                self.cursor = None;
            }
            0x20 => {
                self.reverse_display = value & 1 != 0;
                self.display_enabled = true;
                self.underrun = false;
            }
            0x40 => {
                self.interrupt_mask = value & 3;
                if value & 1 == 0 {
                    self.display_enabled = false;
                }
            }
            0x80 => {
                self.cursor_enabled = value & 1 != 0;
                if !self.cursor_enabled {
                    self.cursor = None;
                }
            }
            _ => {}
        }
    }

    /// Applies a geometry or cursor update once its final byte arrives.
    pub fn write_parameter(&mut self, value: u8) {
        let needed = match self.command {
            0x00 => 5,
            0x80 => 2,
            _ => return,
        };
        if self.parameter_count >= needed {
            return;
        }
        self.parameters[self.parameter_count] = value;
        self.parameter_count += 1;
        if self.parameter_count != needed {
            return;
        }
        if self.command == 0x80 {
            if self.cursor_enabled {
                self.cursor = Some((self.parameters[0], self.parameters[1]));
            }
            return;
        }
        let [horizontal, vertical, character, retrace, attributes] = self.parameters;
        let display_mode = attributes >> 5;
        let previous_lines = self.geometry.total_scanlines();
        self.geometry = Geometry {
            columns: (horizontal & 0x7f) + 2,
            rows: (vertical & 0x3f) + 1,
            scanlines_per_row: (character & 0x1f) + 1,
            retrace_rows: (retrace >> 5) + 1,
            skip_line: character & 0x80 != 0,
            display_mode,
            attributes_per_row: if display_mode & 5 == 0 {
                ((attributes & 0x1f) + 1).min(20)
            } else {
                0
            },
        };
        if self.geometry.total_scanlines() != previous_lines {
            // Keep the current line's deadline when the geometry changes.
            self.refresh_frame_timing();
        }
        self.cursor_mode = (character >> 5) & 3;
        self.blink_period = 32 * u16::from((vertical >> 6) + 1);
    }

    /// Advances the beam and emits events in chronological order.
    pub fn advance(&mut self, mut ticks: u64, mut emit: impl FnMut(Event)) {
        while ticks >= self.ticks_until_scanline() {
            ticks -= self.ticks_until_scanline();
            self.ticks_in_scanline = 0;
            self.advance_scanline(&mut emit);
        }
        self.ticks_in_scanline += ticks;
    }

    fn advance_scanline(&mut self, emit: &mut impl FnMut(Event)) {
        self.scanline += 1;
        if self.scanline >= self.geometry.total_scanlines() {
            self.scanline = 0;
            self.line_fraction = u64::from(self.geometry.total_scanlines()) - 1;
            emit(Event::FrameStart);
        }
        self.schedule_scanline();
        let retrace = self.scanline >= self.geometry.active_scanlines();
        if retrace && !self.vertical_retrace {
            self.blink_count += 1;
            if self.blink_count > self.blink_period {
                self.blink_count = 0;
            }
            let quarter = self.blink_period / 4;
            self.blink_off = self.blink_count < quarter;
            self.cursor_blink_off = self.blink_count <= quarter
                || (2 * quarter..=3 * quarter).contains(&self.blink_count);
            emit(Event::VerticalRetrace);
        }
        self.vertical_retrace = retrace;
        let row_pitch = u16::from(self.geometry.scanlines_per_row);
        if self.display_enabled && !retrace && self.scanline.is_multiple_of(row_pitch) {
            emit(Event::TextRow((self.scanline / row_pitch) as u8));
        }
    }
}
