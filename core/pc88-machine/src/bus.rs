//! PC-8801FA memory decoding and machine-side device wiring.

use std::borrow::Cow;
use std::num::NonZeroU64;

use pc88_crtc::{Crtc, Event};
use pc88_dma::Dma;
use pc88_fdc::{Fdc, Media};
use pc88_irq::{InterruptController, Source};
use pc88_keyboard::Keyboard;
use pc88_opna::{Bank, ClockOverflow, Opna, PcmSample};
use pc88_pio::{Pio, Port, Side};
use pc88_rtc::{Calendar, Rtc};
use pc88_time::{ClockRatio, GuestTick};
use pc88_usart::{EventKind, Usart};
use pc88_video::{Plane, RasterMode, Rgb, Video};

use crate::additions::Apart;
use crate::output::VideoOutput;
use crate::watch::{ArmedWatches, MemoryLocation, MemoryRegion, Write};
use pc88_z80::bus::BusCycle;

use crate::compat_disk::CompatDisk;
use crate::ext_ram::ExtRam;
use crate::profile::{
    BASIC_CAPACITY, BUILTIN_ANK, BasicMode, CpuClock, EXTENSION_CAPACITY, FONT_CAPACITY, GUEST_HZ,
    MachineProfile, Monitor, RomSet, SUBSTITUTE_KANJI,
};

const BASE_RATIO: ClockRatio = ClockRatio::new(1, NonZeroU64::MIN.saturating_add(1));
const SECOND: NonZeroU64 = match NonZeroU64::new(GUEST_HZ) {
    Some(period) => period,
    None => unreachable!(),
};
const PLANES: [Plane; 3] = [Plane::Blue, Plane::Red, Plane::Green];

#[derive(bincode::Encode, bincode::Decode, Clone, Copy, Debug, Eq, PartialEq)]
pub enum DiskRoute {
    SubCpu,
    Compatibility,
}

/// When the lagging devices must catch up with the CPUs.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Deadlines {
    /// Only drive activity and deferred media changes observe the prior CPU step.
    pub(crate) track_drives: bool,
    /// A device event. The scheduler ends a CPU step here.
    pub(crate) boundary: GuestTick,
    /// The earliest change of a sound-chip flag or of the calendar's output
    /// on port 40h. The step that reaches it catches up at its end, where the
    /// per-cycle schedule also raised the IRQ.
    pub(crate) input_change: GuestTick,
}

/// How far the FDC is ahead of `Bus::tick`. Runs end with it at zero, so state
/// files leave it out.
#[derive(Debug, Default)]
struct FdcLead(u64);

impl bincode::Encode for FdcLead {
    fn encode<E: bincode::enc::Encoder>(
        &self,
        _: &mut E,
    ) -> Result<(), bincode::error::EncodeError> {
        debug_assert_eq!(self.0, 0);
        Ok(())
    }
}

impl<Context> bincode::Decode<Context> for FdcLead {
    fn decode<D: bincode::de::Decoder<Context = Context>>(
        _: &mut D,
    ) -> Result<Self, bincode::error::DecodeError> {
        Ok(Self::default())
    }
}

bincode::impl_borrow_decode!(FdcLead);

#[derive(bincode::Encode, bincode::Decode, Debug)]
pub(crate) struct Bus<M> {
    pub(crate) media: M,
    pub(crate) fdc: Fdc,
    pub(crate) irq: InterruptController,
    pub(crate) crtc: Crtc,
    pub(crate) keyboard: Keyboard,
    pub(crate) opna: Opna,
    pub(crate) video: Video,
    pub(crate) output: VideoOutput,
    pub(crate) tick: GuestTick,
    pub(crate) disk_activity: [Option<GuestTick>; 2],
    audio_origin: GuestTick,
    pub(crate) frames: u64,
    /// Scanlines are drawn only once `frames` reaches this count. A
    /// multi-frame run sets it so only the frame it ends on is drawn.
    pub(crate) draw_from_frame: u64,
    pub(crate) text: Vec<u8>,
    pub(crate) dma_hold_until: GuestTick,
    pub(crate) profile: MachineProfile,
    pub(crate) disk_route: DiskRoute,
    pub(crate) roms: RomSet,
    ext_loaded: bool,
    ext_ram: Option<ExtRam>,
    basic: BasicMode,
    rom_boot: bool,
    main_ram: Box<[u8]>,
    text_ram: Box<[u8]>,
    sub_ram: Box<[u8]>,
    pio: Pio,
    dma: Dma,
    rtc: Option<Rtc>,
    usart: Usart,
    compat: CompatDisk,
    clock_600: ClockRatio,
    sub_clock: ClockRatio,
    fdc_lead: FdcLead,
    dma_next: Option<GuestTick>,
    port10: u8,
    pub(crate) port30: u8,
    pub(crate) port31: u8,
    pub(crate) port32: u8,
    port40: u8,
    alu1: u8,
    alu2: u8,
    layers: u8,
    plane: Option<Plane>,
    text_window: u8,
    ext_rom_select: u8,
    kanji_address: [u16; 2],
    motors: u8,
    drive_select: u8,
    pub(crate) watches: ArmedWatches,
    pub(crate) additions: Apart,
}

impl<M: Media> Bus<M> {
    pub(crate) fn new(
        profile: MachineProfile,
        basic: BasicMode,
        rom_boot: bool,
        mut roms: RomSet,
        media: M,
    ) -> Self {
        let ext_loaded = roms.extensions.iter().any(|bank| !bank.is_empty());
        if ext_loaded {
            for bank in &mut roms.extensions {
                bank.resize(EXTENSION_CAPACITY, 0);
            }
        }
        roms.n88.truncate(BASIC_CAPACITY);
        roms.n80.truncate(BASIC_CAPACITY);
        let disk_route = if roms.disk_rom.is_empty() {
            DiskRoute::Compatibility
        } else {
            DiskRoute::SubCpu
        };
        roms.disk_rom.truncate(EXTENSION_CAPACITY);
        roms.font.truncate(FONT_CAPACITY);
        let mut sub_ram = vec![0; 0x8000].into_boxed_slice();
        sub_ram[..0x2000].fill(0xff);
        sub_ram[..2].copy_from_slice(&[0x18, 0xfe]);
        sub_ram[..roms.disk_rom.len()].copy_from_slice(&roms.disk_rom);
        fill_sub_ram(&mut sub_ram);
        Self {
            profile,
            basic,
            rom_boot,
            disk_route,
            media,
            roms,
            ext_loaded,
            ext_ram: ExtRam::new(profile.ext_ram_cards),
            main_ram: main_ram_at_power_on(),
            text_ram: text_ram_at_power_on(),
            sub_ram,
            pio: Pio::default(),
            dma: Dma::default(),
            fdc: Fdc::default(),
            irq: InterruptController::default(),
            crtc: Crtc::from_monitor_clock(profile.monitor, SECOND),
            keyboard: Keyboard::default(),
            opna: Opna::with_chip(ClockRatio::new(4_000_000, SECOND), profile.sound_chip),
            video: Video::default(),
            output: VideoOutput::default(),
            rtc: Rtc::new(
                Calendar {
                    year: 24,
                    month: 2,
                    day: 28,
                    weekday: 3,
                    hour: 23,
                    minute: 59,
                    second: 58,
                },
                SECOND,
            ),
            usart: Usart::default(),
            compat: CompatDisk::default(),
            clock_600: ClockRatio::new(600, SECOND),
            sub_clock: BASE_RATIO,
            fdc_lead: FdcLead::default(),
            tick: GuestTick::default(),
            disk_activity: [None; 2],
            audio_origin: GuestTick::default(),
            dma_hold_until: GuestTick::default(),
            dma_next: None,
            frames: 0,
            draw_from_frame: 0,
            text: Vec::new(),
            port10: 0,
            port30: 1,
            // The N88 bootstrap selects N80 ROM via port $31.
            port31: 0x19,
            port32: 0,
            port40: 0,
            alu1: 0,
            alu2: 0,
            layers: 0,
            plane: None,
            text_window: 0,
            ext_rom_select: 0xff,
            kanji_address: [0; 2],
            motors: 0,
            drive_select: 0,
            watches: ArmedWatches::default(),
            additions: Apart::default(),
        }
    }

    pub(crate) fn set_calendar(&mut self, calendar: Calendar) -> bool {
        if let Some(rtc) = Rtc::new(calendar, SECOND) {
            self.rtc = Some(rtc);
            true
        } else {
            false
        }
    }

    pub(crate) fn restore_reset_state(&mut self, previous: &mut Self, preserve_ram: bool) {
        self.tick = previous.tick;
        self.audio_origin = previous.tick;
        self.frames = previous.frames;
        self.rtc = previous.rtc.take();
        if let Some(rtc) = &mut self.rtc {
            rtc.reset_interface();
        }
        // Like Bubilator88Core, the sub-system's RAM returns to its pattern at
        // every reset; DISK.ROM sets it up again.
        if preserve_ram {
            std::mem::swap(&mut self.main_ram, &mut previous.main_ram);
            std::mem::swap(&mut self.text_ram, &mut previous.text_ram);
            if let (Some(ram), Some(old)) = (&mut self.ext_ram, &mut previous.ext_ram) {
                ram.take_contents_from(old);
            }
            self.video.preserve_planes_from(&mut previous.video);
            self.opna.preserve_adpcm_ram_from(&mut previous.opna);
        }
    }

    fn n88(&self) -> bool {
        self.port31 & 4 == 0
    }

    fn graphics_selected(&self) -> bool {
        if self.port32 & 0x40 != 0 {
            self.alu2 & 0x80 != 0
        } else {
            self.plane.is_some()
        }
    }

    fn text_selected(&self, address: u16) -> bool {
        address >= 0xf000 && (self.basic.standard_speed_waits() || self.port32 & 0x10 == 0)
    }

    fn ram_address(&self, address: u16) -> usize {
        if (0x8000..0x8400).contains(&address) && self.port31 & 6 == 0 {
            usize::from((u16::from(self.text_window) << 8).wrapping_add(address & 0x03ff))
        } else {
            usize::from(address)
        }
    }

    pub(crate) fn read_main(&mut self, address: u16) -> u8 {
        if self.main_alu_selected(address) {
            return self
                .video
                .read_alu(usize::from(address - 0xc000), self.alu2 & 7)
                .unwrap_or(0xff);
        }
        self.peek_main(address)
    }

    fn main_alu_selected(&self, address: u16) -> bool {
        address >= 0xc000 && self.port32 & 0x40 != 0 && self.graphics_selected()
    }

    pub(crate) fn peek_main(&self, address: u16) -> u8 {
        if address < 0x8000
            && let Some(value) = self.ext_ram.as_ref().and_then(|ram| ram.read(address))
        {
            return value;
        }
        if address < 0x8000 && self.port31 & 2 == 0 {
            if address >= 0x6000 && self.n88() && self.ext_rom_select != 0xff {
                return if self.ext_loaded && self.ext_rom_select & 1 == 0 {
                    self.roms.extensions[usize::from(self.port32 & 3)]
                        [usize::from(address - 0x6000)]
                } else {
                    0xff
                };
            }
            let basic = if self.n88() {
                &self.roms.n88
            } else {
                &self.roms.n80
            };
            return basic.get(usize::from(address)).copied().unwrap_or(0xff);
        }
        if address >= 0xc000 && self.graphics_selected() {
            let offset = usize::from(address - 0xc000);
            if self.port32 & 0x40 != 0 {
                return self.video.peek_alu(offset, self.alu2 & 7).unwrap_or(0xff);
            }
            return self
                .plane
                .and_then(|plane| self.video.read_plane(plane, offset))
                .unwrap_or(0xff);
        }
        if self.text_selected(address) {
            return self.text_ram[usize::from(address - 0xf000)];
        }
        self.main_ram[self.ram_address(address)]
    }

    pub(crate) fn write_main(&mut self, address: u16, value: u8) {
        if self.watches.armed() {
            self.write_main_watched(address, value);
        } else {
            self.store_main(address, value);
        }
    }

    /// Writes as `store_main` does and reports the bytes it reached to the watches.
    fn write_main_watched(&mut self, address: u16, value: u8) {
        let alu = address >= 0xc000 && self.graphics_selected() && self.port32 & 0x40 != 0;
        let locations: Vec<MemoryLocation> = self.write_locations(address);
        let before: Vec<u8> = locations.iter().map(|&at| self.peek_location(at)).collect();
        self.store_main(address, value);
        let changes: Vec<_> = locations
            .iter()
            .zip(before)
            .map(|(&at, before)| (at, before, self.peek_location(at)))
            .collect();
        let write = Write {
            address,
            value,
            via_alu: alu,
        };
        self.watches.observe(write, &changes);
    }

    /// The bytes a main-CPU write to `address` may change, as `store_main` routes it.
    fn write_locations(&self, address: u16) -> Vec<MemoryLocation> {
        if address < 0x8000
            && let Some(ram) = &self.ext_ram
            && ram.write_target(address).is_some()
        {
            return vec![MemoryLocation::ExtRam(address)];
        }
        if address >= 0xc000 && self.graphics_selected() {
            let offset = usize::from(address - 0xc000);
            return if self.port32 & 0x40 != 0 {
                PLANES
                    .map(|plane| MemoryLocation::Region(MemoryRegion::plane(plane), offset))
                    .to_vec()
            } else {
                self.plane
                    .map(|plane| MemoryLocation::Region(MemoryRegion::plane(plane), offset))
                    .into_iter()
                    .collect()
            };
        }
        if self.text_selected(address) {
            return vec![MemoryLocation::Region(
                MemoryRegion::TextRam,
                usize::from(address - 0xf000),
            )];
        }
        vec![MemoryLocation::Region(
            MemoryRegion::Ram,
            self.ram_address(address),
        )]
    }

    fn peek_location(&self, location: MemoryLocation) -> u8 {
        match location {
            MemoryLocation::ExtRam(address) => self
                .ext_ram
                .as_ref()
                .and_then(|ram| ram.write_target(address))
                .unwrap_or(0xff),
            MemoryLocation::Region(region, offset) => {
                self.peek_region(region, offset).unwrap_or(0xff)
            }
        }
    }

    pub(crate) fn peek_region(&self, region: MemoryRegion, offset: usize) -> Option<u8> {
        match region {
            MemoryRegion::Ram => self.main_ram.get(offset).copied(),
            MemoryRegion::TextRam => self.text_ram.get(offset).copied(),
            MemoryRegion::GvramBlue => self.video.read_plane(Plane::Blue, offset),
            MemoryRegion::GvramRed => self.video.read_plane(Plane::Red, offset),
            MemoryRegion::GvramGreen => self.video.read_plane(Plane::Green, offset),
        }
    }

    fn store_main(&mut self, address: u16, value: u8) {
        if address < 0x8000
            && let Some(ram) = &mut self.ext_ram
            && ram.write(address, value)
        {
            return;
        }
        if address >= 0xc000 && self.graphics_selected() {
            let offset = usize::from(address - 0xc000);
            if self.port32 & 0x40 != 0 {
                self.video.write_alu(offset, value, self.alu1, self.alu2);
            } else if let Some(plane) = self.plane {
                self.video.write_plane(plane, offset, value);
            }
        } else if self.text_selected(address) {
            self.text_ram[usize::from(address - 0xf000)] = value;
        } else {
            let offset = self.ram_address(address);
            self.main_ram[offset] = value;
        }
    }

    /// Whether a write would leave every byte of main and text RAM as it is.
    pub(crate) fn already_holds(&self, address: u16, value: u8) -> bool {
        if address < 0x8000
            && let Some(current) = self
                .ext_ram
                .as_ref()
                .and_then(|ram| ram.write_target(address))
        {
            return current == value;
        }
        if address >= 0xc000 && self.graphics_selected() {
            return true;
        }
        if self.text_selected(address) {
            return self.text_ram[usize::from(address - 0xf000)] == value;
        }
        self.main_ram[self.ram_address(address)] == value
    }

    /// The first address and the length of the main RAM that the main CPU
    /// accesses without decoding: nothing hides it, and `ram_read_wait` is its
    /// WAIT. It changes only at this CPU's own ports.
    pub(crate) fn plain_ram(&self) -> (u16, u32) {
        if !self.stable_ram_wait() {
            return (0, 0);
        }
        let first = if self.port31 & 6 == 0 {
            0x8400 // after the text window
        } else if self.port31 & 2 == 0 || self.ext_ram.as_ref().is_some_and(ExtRam::is_mapped) {
            0x8000
        } else {
            0
        };
        let end = if self.graphics_selected() {
            0xc000
        } else if self.text_selected(0xf000) {
            0xf000
        } else {
            0x1_0000
        };
        (first, end - u32::from(first))
    }

    pub(crate) fn plain_byte(&mut self, address: u16) -> &mut u8 {
        &mut self.main_ram[usize::from(address)]
    }

    /// These ports can change without first capturing elapsed scanlines
    /// or advancing the other devices.
    pub(crate) fn is_private_port(&self, cycle: BusCycle) -> bool {
        match cycle {
            BusCycle::IoRead(port) => {
                matches!(
                    port as u8,
                    // Main-bank data reads return latched values. Only the
                    // extended bank has the advancing ADPCM data port.
                    0x31 | 0x32 | 0x45 | 0x5c | 0x70 | 0x71 | 0xe2 | 0xe3 | 0xe8..=0xef
                )
            }
            BusCycle::IoWrite { port, value } => match port as u8 {
                // Selecting an SSG register only updates the address latch.
                // FM selections can start BUSY or change the prescaler.
                0x44 => value <= 0x0f,
                // Mode and palette writes must first capture earlier scanlines.
                0x34 | 0x35 | 0x5c..=0x5f | 0x70 | 0x71 | 0x78 | 0xe2 | 0xe3 | 0xe8..=0xef => true,
                _ => false,
            },
            _ => false,
        }
    }

    /// Whether reading this main-CPU port has no side effect and returns the
    /// same value until the next deadline.
    pub(crate) fn is_stable_status(&self, port: u16) -> bool {
        is_status_port(port) && (!matches!(port as u8, 0x44 | 0x46) || self.opna.status_is_stable())
    }

    pub(crate) fn read_sub(&self, address: u16) -> u8 {
        self.sub_ram[usize::from(address & 0x7fff)]
    }

    pub(crate) fn write_sub(&mut self, address: u16, value: u8) {
        let address = address & 0x7fff;
        if address >= 0x4000 {
            self.sub_ram[usize::from(address)] = value;
        }
    }

    /// The 8-row ANK font: the loaded ROM when complete, otherwise the built-in one.
    pub(crate) fn font(&self) -> &[u8] {
        if self.roms.font.len() == FONT_CAPACITY {
            self.roms.font.as_slice()
        } else {
            BUILTIN_ANK
        }
    }

    pub(crate) fn glyph(&self, code: u8, row: u8) -> u8 {
        self.font()[usize::from(code) * 8 + usize::from(row & 7)]
    }

    pub(crate) fn font_row(&self, cell_line: usize) -> usize {
        match self.profile.monitor {
            Monitor::Khz15 => cell_line,
            Monitor::Khz24 => cell_line / 2,
        }
    }

    pub(crate) fn raster_mode(&self) -> Option<RasterMode> {
        if self.port31 & 8 == 0 {
            return None;
        }
        let mask = !(self.layers >> 1) & 7;
        Some(match self.port31 & 0x11 {
            0 => RasterMode::Mono400,
            // Per-plane suppression through port 53 only applies to mono graphics.
            0x10 | 0x11 => RasterMode::Color200 { plane_mask: 7 },
            _ => RasterMode::Mono200 { plane_mask: mask },
        })
    }

    pub(crate) fn text_visible(&self) -> bool {
        self.layers & 1 == 0 && self.crtc_active()
    }

    pub(crate) fn crtc_active(&self) -> bool {
        self.crtc.read_status() & 0x10 != 0
    }

    pub(crate) fn text_glyph(&self, column: usize, line: usize) -> Option<u8> {
        let geometry = self.crtc.geometry();
        let width = usize::from(geometry.columns);
        let pitch = usize::from(geometry.scanlines_per_row);
        let span = pitch * usize::from(geometry.rows_per_fetch());
        if !self.text_visible()
            || column >= width
            || line >= usize::from(geometry.active_scanlines())
        {
            return None;
        }
        let stride = width + usize::from(geometry.attributes_per_row) * 2;
        let column = if self.port30 & 1 != 0 {
            column
        } else {
            column & !1
        };
        let code = *self.shown_text().get(line / span * stride + column)?;
        let cell_line = line % span;
        let font_row = if cell_line < pitch {
            self.font_row(cell_line)
        } else {
            usize::MAX
        };
        Some(if font_row < 8 {
            self.glyph(code, font_row as u8)
        } else {
            0
        })
    }

    fn read_kanji(&self, level: usize, left: bool) -> u8 {
        let rom = if self.roms.kanji[level].is_empty() {
            SUBSTITUTE_KANJI[level]
        } else {
            self.roms.kanji[level].as_slice()
        };
        rom.get(usize::from(self.kanji_address[level]) * 2 + usize::from(!left))
            .copied()
            .unwrap_or(0xff)
    }

    fn set_kanji_address(&mut self, level: usize, high: bool, value: u8) {
        let mut bytes = self.kanji_address[level].to_le_bytes();
        bytes[usize::from(high)] = value;
        self.kanji_address[level] = u16::from_le_bytes(bytes);
    }

    /// The fetched text up to where a special control character ended it.
    pub(crate) fn shown_text(&self) -> &[u8] {
        let end = self
            .additions
            .0
            .text_end
            .map_or(usize::MAX, |end| end as usize);
        &self.text[..self.text.len().min(end)]
    }

    /// The background of monochrome screens, which each palette mode keeps for
    /// itself.
    pub(crate) fn background(&self) -> Rgb {
        if self.port32 & 0x20 == 0 {
            self.additions.0.digital_background
        } else {
            self.video.colors().1
        }
    }

    pub(crate) fn read_main_port(&mut self, port: u16) -> u8 {
        match decoded_main_port(port) {
            port @ (0..=0x0e) => self.keyboard.read(port),
            0x20 => {
                let (value, event) = self.usart.read_data(self.tick);
                if event.is_some() {
                    self.irq.clear(Source::ReceiveReady);
                }
                value
            }
            0x21 => self.usart.status(),
            0x30 => match self.basic {
                BasicMode::N => 0xc2,
                _ => 0xc3,
            },
            0x31 => match self.basic {
                BasicMode::V2 => 0x79,
                BasicMode::V1Hard => 0xf9,
                _ => 0xb9,
            },
            0x32 => self.port32,
            0x40 => {
                0xc4 | (u8::from(self.rom_boot) << 3)
                    | (u8::from(self.rtc.as_ref().is_some_and(Rtc::data_out)) << 4)
                    | (u8::from(self.crtc.vertical_retrace()) << 5)
                    | (u8::from(self.profile.monitor == Monitor::Khz15) << 1)
            }
            0x44 => self.opna.read_status(Bank::Main),
            0x45 => self.read_opna(Bank::Main),
            0x46 => self.opna.read_status(Bank::Extended),
            0x47 => self.read_opna(Bank::Extended),
            0x50 => self.crtc.read_parameter(),
            0x51 => self.crtc.read_status(),
            0x5c => 0xf8 | self.plane.map_or(0, |plane| 1 << plane as u8),
            port @ 0x60..=0x68 => self.dma.read_port(port),
            0x6e => {
                if self.profile.main_cpu_clock == CpuClock::Mhz8 {
                    0
                } else {
                    0x80
                }
            }
            0x70 => self.text_window,
            0x71 => self.ext_rom_select,
            0xe2 if self.ext_ram.is_some() => {
                self.ext_ram.as_ref().map_or(0xff, ExtRam::read_control)
            }
            0xe3 if self.ext_ram.is_some() => {
                self.ext_ram.as_ref().map_or(0xff, ExtRam::read_select)
            }
            0xe8 => self.read_kanji(0, false),
            0xe9 => self.read_kanji(0, true),
            0xec => self.read_kanji(1, false),
            0xed => self.read_kanji(1, true),
            p @ 0xfc..=0xff if self.disk_route == DiskRoute::Compatibility => self.compat.read(p),
            p @ 0xfc..=0xff => self.pio.read(Side::Main, pio_port(p)).value,
            _ => 0xff,
        }
    }

    pub(crate) fn write_main_port(&mut self, port: u16, value: u8) {
        match decoded_main_port(port) {
            0x10 => {
                self.port10 = value;
                self.calendar_pins();
            }
            0x20 => {
                self.usart.write_data(value, self.tick);
            }
            0x21 => {
                if self
                    .usart
                    .write_control(value, self.tick)
                    .is_some_and(|e| e.kind == EventKind::ReceiveCleared)
                {
                    self.irq.clear(Source::ReceiveReady);
                }
            }
            0x30 => self.port30 = value,
            0x31 => self.port31 = value,
            0x32 => {
                self.port32 = value;
                if value & 0x40 != 0 {
                    self.plane = None;
                }
                let was_masked = self.irq.sound_masked();
                self.irq.set_sound_masked(value & 0x80 != 0);
                // Only unmasking presents a held sound IRQ again. 怨霊戦記's
                // timer handler rewrites this port for TMODE with the IRQ still
                // high, and a request on every write re-entered it until the
                // stack overran.
                if was_masked && value & 0x80 == 0 && self.opna.irq() {
                    self.irq.request(Source::SoundTimer);
                }
            }
            0x34 => self.alu1 = value,
            0x35 => self.alu2 = value,
            0x40 => {
                self.port40 = value;
                self.calendar_pins();
            }
            0x44 => self.opna.select_address(Bank::Main, value),
            0x45 => self.write_opna(Bank::Main, value),
            0x46 => self.opna.select_address(Bank::Extended, value),
            0x47 => self.write_opna(Bank::Extended, value),
            0x50 => self.crtc.write_parameter(value),
            0x51 => self.crtc.write_command(value),
            0x52 => self.additions.0.digital_background = Rgb::digital(value >> 4),
            0x53 => self.layers = value,
            p @ 0x54..=0x5b => {
                self.video
                    .write_palette(usize::from(p - 0x54), value, self.port32 & 0x20 != 0)
            }
            p @ 0x5c..=0x5e => self.plane = Some(PLANES[usize::from(p - 0x5c)]),
            0x5f => self.plane = None,
            port @ 0x60..=0x68 => self.dma.write_port(port, value),
            0x70 => self.text_window = value,
            0x71 => self.ext_rom_select = value,
            0xe2 => self
                .ext_ram
                .iter_mut()
                .for_each(|ram| ram.write_control(value)),
            0xe3 => self.ext_ram.iter_mut().for_each(|ram| ram.select(value)),
            0x78 => self.text_window = self.text_window.wrapping_add(1),
            0xe4 => self.irq.write_control(value),
            0xe6 => self.irq.write_mask(value),
            0xe8 => self.set_kanji_address(0, false, value),
            0xe9 => self.set_kanji_address(0, true, value),
            0xec => self.set_kanji_address(1, false, value),
            0xed => self.set_kanji_address(1, true, value),
            p @ 0xfc..=0xff => self.write_main_disk(p, value),
            _ => {}
        }
    }

    fn write_main_disk(&mut self, port: u8, value: u8) {
        if self.disk_route == DiskRoute::SubCpu {
            self.pio.write(Side::Main, pio_port(port), value);
        } else {
            if self
                .compat
                .write(port, value, &mut self.media, &self.sub_ram)
            {
                self.irq.request(Source::Expansion3);
            }
            if let Some(unit) = self.compat.take_activity() {
                self.disk_activity[usize::from(unit)] = Some(self.tick);
            }
            self.handle_idle_drives(self.tick);
        }
    }

    pub(crate) fn read_sub_port(&mut self, port: u16, instruction_elapsed: u64) -> u8 {
        match port as u8 {
            0xf8 => {
                self.fdc.terminal_count();
                self.handle_idle_drives(self.tick);
                0xff
            }
            0xfa => self.fdc.status(),
            0xfb => {
                let value = self
                    .fdc
                    .read_data_with_instruction_progress(&self.media, instruction_elapsed);
                self.handle_idle_drives(self.tick);
                value
            }
            p @ 0xfc..=0xff => self.pio.read(Side::Sub, pio_port(p)).value,
            _ => 0xff,
        }
    }

    pub(crate) fn write_sub_port(&mut self, port: u16, value: u8) {
        match port as u8 {
            0xf4 => {
                self.drive_select = value;
                self.fdc.set_drive_control(value);
            }
            0xf7 => self.drive_select = value,
            0xf8 => self.motors = value & 3,
            0xfb => {
                self.fdc.write_data(value, &mut self.media);
                self.handle_idle_drives(self.tick);
            }
            p @ 0xfc..=0xff => {
                self.pio.write(Side::Sub, pio_port(p), value);
            }
            _ => {}
        }
    }

    pub(crate) fn drive_busy(&self, unit: u8) -> bool {
        match self.disk_route {
            DiskRoute::SubCpu => self.fdc.drive_busy(unit),
            DiskRoute::Compatibility => self.compat.drive_busy(unit),
        }
    }

    pub(crate) fn handle_idle_drives(&mut self, at: GuestTick) {
        if !self.media.needs_idle_notification() {
            return;
        }
        for unit in 0..2 {
            if !self.drive_busy(unit) {
                self.media.drive_idle(unit, at.value());
            }
        }
    }

    fn calendar_pins(&mut self) {
        if let Some(rtc) = &mut self.rtc {
            rtc.set_pins(
                self.port10 & 7,
                self.port10 & 8 != 0,
                self.port40 & 4 != 0,
                self.port40 & 2 != 0,
            );
        }
    }

    fn read_opna(&mut self, bank: Bank) -> u8 {
        let previous = self.opna.irq();
        let value = self.opna.read_data(bank);
        self.sound_irq(previous);
        value
    }

    fn write_opna(&mut self, bank: Bank, value: u8) {
        let previous = self.opna.irq();
        self.opna.write_data(bank, value);
        self.sound_irq(previous);
    }

    fn sound_irq(&mut self, previous: bool) {
        if !previous && self.opna.irq() {
            self.irq.request(Source::SoundTimer);
        } else if previous && !self.opna.irq() {
            self.irq.clear(Source::SoundTimer);
        }
    }

    pub(crate) fn advance(
        &mut self,
        until: GuestTick,
        mut emit: impl FnMut(PcmSample),
    ) -> Result<(), ClockOverflow> {
        if until < self.tick {
            return Err(ClockOverflow);
        }
        self.catch_up(until, GuestTick::default(), &mut emit)
    }

    /// Brings the devices from their own tick up to the CPUs' tick `until`.
    ///
    /// `step_start` is where the CPUs' last step began. A pending disk change
    /// takes effect there, as it did when the devices followed every bus cycle.
    pub(crate) fn catch_up(
        &mut self,
        until: GuestTick,
        step_start: GuestTick,
        emit: &mut impl FnMut(PcmSample),
    ) -> Result<(), ClockOverflow> {
        while self.tick < until {
            let step = (until.value() - self.tick.value()).min(self.next_device_delta());
            self.advance_to_boundary(step, step_start.max(self.tick), emit)?;
        }
        Ok(())
    }

    /// Deadlines computed from the devices' own tick. They stay valid until
    /// the devices advance or a port access changes their state. With
    /// `fdc_apart`, the caller advances the FDC with the sub CPU.
    pub(crate) fn deadlines(&self, fdc_apart: bool) -> Deadlines {
        let after = |ticks: Option<u64>| {
            ticks
                .and_then(|ticks| self.tick.checked_advance(ticks))
                .unwrap_or(GuestTick::new(u64::MAX))
        };
        let track_drives = self.media.needs_idle_notification();
        Deadlines {
            track_drives,
            boundary: after(Some(self.device_delta(track_drives, fdc_apart))),
            input_change: after(self.opna.ticks_until_flag_change()).min(after(
                self.rtc.as_ref().and_then(Rtc::ticks_until_data_out_change),
            )),
        }
    }

    /// The deadlines after a catch-up that neither reached `previous`'s
    /// `input_change` nor accessed the sound chip or the calendar, so time has
    /// not moved it. Computing it takes a wide division.
    pub(crate) fn next_boundary(&self, previous: Deadlines, fdc_apart: bool) -> Deadlines {
        debug_assert!(previous.input_change <= self.deadlines(fdc_apart).input_change);
        let track_drives = self.media.needs_idle_notification();
        Deadlines {
            track_drives,
            boundary: self
                .tick
                .checked_advance(self.device_delta(track_drives, fdc_apart))
                .unwrap_or(GuestTick::new(u64::MAX)),
            input_change: previous.input_change,
        }
    }

    /// Whether this cycle accesses the PIO between the CPUs. Only such cycles
    /// see or change its state, which does not depend on time.
    pub(crate) fn is_pio(&self, cycle: BusCycle) -> bool {
        matches!(cycle, BusCycle::IoRead(port) | BusCycle::IoWrite { port, .. } if port as u8 >= 0xfc)
            && self.disk_route == DiskRoute::SubCpu
    }

    /// The main CPU's port FEh, which only accesses to the PIO change.
    pub(crate) fn main_pio_status(&self) -> Option<u8> {
        (self.disk_route == DiskRoute::SubCpu).then(|| self.pio.status(Side::Main))
    }

    /// Counts an odd number of the main CPU's reads of `main_pio_status`.
    pub(crate) fn flip_main_poll_boundary(&mut self) {
        let next = !self.pio.at_poll_boundary(Side::Main);
        self.pio.set_poll_boundary(Side::Main, next);
    }

    /// The disk CPU's port FEh, which only accesses to the PIO change.
    pub(crate) fn sub_pio_status(&self) -> u8 {
        self.pio.status(Side::Sub)
    }

    pub(crate) fn sub_poll_boundary(&self) -> bool {
        self.pio.at_poll_boundary(Side::Sub)
    }

    pub(crate) fn set_sub_poll_boundary(&mut self, next: bool) {
        self.pio.set_poll_boundary(Side::Sub, next);
    }

    fn next_device_delta(&self) -> u64 {
        self.device_delta(self.media.needs_idle_notification(), false)
    }

    /// The FDC's next event.
    pub(crate) fn fdc_event_at(&self) -> GuestTick {
        self.tick
            .checked_advance(self.fdc_delta())
            .unwrap_or(GuestTick::new(u64::MAX))
    }

    /// Advances the FDC alone, not past its next event. Only the sub CPU's
    /// ports and interrupt observe it, unless a disk change is pending.
    pub(crate) fn run_fdc_to(&mut self, at: GuestTick) -> Result<(), ClockOverflow> {
        debug_assert!(at <= self.fdc_event_at());
        let ticks = at
            .value()
            .saturating_sub(self.tick.value() + self.fdc_lead.0);
        self.fdc_lead.0 += ticks;
        self.advance_fdc(ticks, at)
    }

    fn advance_fdc(&mut self, ticks: u64, at: GuestTick) -> Result<(), ClockOverflow> {
        if ticks == 0 {
            return Ok(());
        }
        // A busy drive stays so until a port access or the end of this step.
        for unit in 0..2 {
            if self.drive_busy(unit) {
                self.disk_activity[usize::from(unit)] = Some(at);
            }
        }
        self.fdc
            .advance(self.sub_clock.advance(ticks).ok_or(ClockOverflow)?);
        Ok(())
    }

    fn fdc_delta(&self) -> u64 {
        self.fdc
            .cycles_until_event()
            .and_then(|cycles| cycles.checked_mul(2))
            .map_or(u64::MAX, |cycles| {
                cycles.saturating_sub(self.sub_clock.remainder()).max(1) + self.fdc_lead.0
            })
    }

    /// Until when the sub CPU's surroundings change only by the CPUs' own port
    /// accesses, and no frame ends.
    pub(crate) fn sub_quiet_until(&self) -> GuestTick {
        self.tick
            .checked_advance(self.fdc_delta().min(self.crtc.min_ticks_until_frame()))
            .unwrap_or(self.tick)
    }

    fn device_delta(&self, track_drives: bool, fdc_apart: bool) -> u64 {
        // Keep individual DMA boundaries while a disk change waits for a step.
        let dma = match self.dma_next {
            Some(deadline) if track_drives => {
                deadline.value().saturating_sub(self.tick.value()).max(1)
            }
            _ => u64::MAX,
        };
        // This runs at every synchronization, and 32-bit hosts divide `u64`
        // slowly. The remainder is below GUEST_HZ, which fits in `u32`.
        const { assert!(GUEST_HZ <= u32::MAX as u64) };
        let periodic = ((GUEST_HZ - self.clock_600.remainder()) as u32).div_ceil(600);
        // Without text transfers or row WAITs, only a change of retrace
        // affects the CPUs. Keep individual steps for pending media changes.
        let mut display = self.crtc.ticks_until_scanline();
        if !track_drives && self.stable_ram_wait() && self.dma_next.is_none() {
            let geometry = self.crtc.geometry();
            let line = self.crtc.scanline();
            // Reprogramming the geometry can leave the retrace flag out
            // of step until the next line. Each later line lasts at least
            // the whole-number part of the average line period.
            if self.crtc.vertical_retrace() == (line >= geometry.active_scanlines()) {
                let end = if self.crtc.vertical_retrace() {
                    geometry.total_scanlines()
                } else {
                    geometry.active_scanlines()
                };
                let more = end.saturating_sub(line + 1);
                display += u64::from(more)
                    * (self.crtc.frame_ticks() / u64::from(geometry.total_scanlines()));
            }
        }
        display
            .min(dma)
            .min(if fdc_apart && !track_drives {
                u64::MAX
            } else {
                self.fdc_delta()
            })
            .min(u64::from(periodic))
    }

    pub(crate) fn advance_to_boundary(
        &mut self,
        step: u64,
        idle_at: GuestTick,
        emit: &mut impl FnMut(PcmSample),
    ) -> Result<(), ClockOverflow> {
        debug_assert!(step > 0 && step <= self.next_device_delta());
        let tick = self.tick.checked_advance(step).ok_or(ClockOverflow)?;
        let previous = self.opna.irq();
        let beep = self.port40;
        let origin = self.audio_origin.value();
        self.opna.advance_ticks_with_audio(step, |mut sample| {
            sample.tick = GuestTick::new(origin + sample.tick.value());
            let level = beep_at(beep, sample.tick);
            sample.left = sample.left.saturating_add(level);
            sample.right = sample.right.saturating_add(level);
            emit(sample);
        })?;
        self.sound_irq(previous);
        if let Some(rtc) = &mut self.rtc {
            rtc.advance_ticks(step);
        }
        if self.clock_600.advance(step).ok_or(ClockOverflow)? != 0 {
            self.irq.request(Source::PeriodicClock);
        }
        let lead = self.fdc_lead.0.min(step);
        self.fdc_lead.0 -= lead;
        self.advance_fdc(step - lead, tick)?;
        self.handle_idle_drives(idle_at);
        self.tick = tick;
        // The scanline sees all earlier bytes, but a transfer on the
        // scanline tick itself still follows the CRTC event.
        if self.dma_next.is_some_and(|at| at < tick) {
            self.flush_text_dma(GuestTick::new(tick.value() - 1));
        }
        let mut frame_start = false;
        let mut retrace = false;
        let mut text_row = None;
        let mut remaining = step;
        while remaining != 0 {
            let line_ticks = self.crtc.ticks_until_scanline();
            if remaining >= line_ticks
                && !self.crtc.vertical_retrace()
                && self.frames >= self.draw_from_frame
            {
                let mut output = std::mem::take(&mut self.output);
                output.capture(self);
                self.output = output;
            }
            let delta = remaining.min(line_ticks);
            self.crtc.advance(delta, |event| match event {
                Event::FrameStart => frame_start = true,
                Event::VerticalRetrace => retrace = true,
                Event::TextRow(row) => text_row = Some(row),
            });
            remaining -= delta;
        }
        if frame_start {
            self.frames += 1;
            let mut output = std::mem::take(&mut self.output);
            output.finish(self);
            self.output = output;
            // The output now holds the rows it shows.
            self.video.clear_changes();
        }
        if retrace {
            // VRTC is gated by the interrupt controller, separately from CRTC status.
            self.irq.request(Source::VerticalRetrace);
            self.dma.begin_vertical_retrace();
            self.text.clear();
            self.additions.0.text_end = None;
            self.dma_next = Some(self.tick);
        }
        self.flush_text_dma(self.tick);
        // Standard-speed modes charge DMA bus time at each displayed row.
        if let Some(row) = text_row
            && self.basic.standard_speed_waits()
            && self.dma.text_transfer_len().is_some()
        {
            self.hold_bus_for_text_row(row)?;
        }
        Ok(())
    }

    fn hold_bus_for_text_row(&mut self, row: u8) -> Result<(), ClockOverflow> {
        let geometry = self.crtc.geometry();
        // Skip-line display rows after the first of a pair fetch nothing.
        let per_fetch = geometry.rows_per_fetch();
        if u16::from(row) % per_fetch != 0 {
            return Ok(());
        }
        let row = u16::from(row) / per_fetch;
        let stride = usize::from(geometry.columns) + 2 * usize::from(geometry.attributes_per_row);
        let bytes = if self.dma_next.is_some() {
            self.text.len() + self.remaining_text().len()
        } else {
            self.text.len()
        };
        let row_bytes = bytes.saturating_sub(usize::from(row) * stride).min(stride);
        let fast = self.profile.main_cpu_clock == CpuClock::Mhz8;
        let tstates_per_byte = 4 + u64::from(fast) + u64::from(self.profile.memory_wait);
        let hold = row_bytes as u64
            * tstates_per_byte
            * self.profile.main_cpu_clock.guest_ticks_per_tstate();
        let deadline = self.tick.checked_advance(hold).ok_or(ClockOverflow)?;
        self.dma_hold_until = self.dma_hold_until.max(deadline);
        Ok(())
    }

    pub(crate) fn text_dma_active(&self) -> bool {
        self.dma_next.is_some()
    }

    /// The first address and the length of the RAM that the text DMA in progress
    /// may still read, or an empty block.
    pub(crate) fn text_dma_block(&self) -> (u16, u32) {
        self.dma
            .text_block()
            .filter(|_| self.dma_next.is_some())
            .map_or((0, 0), |(first, length)| (first, length as u32))
    }

    /// Whether the text DMA in progress may read what a main-CPU write to
    /// `address` changes.
    pub(crate) fn text_dma_reads(&self, address: u16) -> bool {
        let (first, length) = self.text_dma_block();
        let address = self.ram_address(address) as u16;
        u32::from(address.wrapping_sub(first)) < length
    }

    /// Fetches the text bytes due by `through`, which may be ahead of the
    /// other devices. Nothing else reads them before the next scanline.
    pub(crate) fn flush_text_dma(&mut self, through: GuestTick) {
        while let Some(at) = self.dma_next
            && at <= through
        {
            self.text_dma(at);
        }
    }

    /// The text bytes of the current transfer. A transfer outlasts the vertical
    /// retrace and so the frame boundary, where hosts observe the guest, so the
    /// bytes it has not fetched yet are read as the RAM holds them now.
    pub(crate) fn whole_text(&self) -> Cow<'_, [u8]> {
        if self.dma_next.is_none() {
            return Cow::Borrowed(self.shown_text());
        }
        let mut text = self.text.clone();
        text.extend(
            self.remaining_text()
                .map(|address| self.read_text_dma(address)),
        );
        let end = (1..=text.len() / self.crtc.geometry().bytes_per_row().max(1)).find_map(|rows| {
            let end = rows * self.crtc.geometry().bytes_per_row();
            self.special_control(&text[..end])
                .is_some_and(|control| control & 3 != 0)
                .then_some(end)
        });
        text.truncate(end.unwrap_or(text.len()));
        Cow::Owned(text)
    }

    /// The addresses that the DMA has yet to read for this frame.
    fn remaining_text(&self) -> impl ExactSizeIterator<Item = u16> {
        let bytes = self.crtc.geometry().bytes_per_frame();
        self.dma
            .remaining_text_addresses()
            .take(bytes.saturating_sub(self.text.len()))
    }

    /// The special control character of the row that `text` has just completed:
    /// bit 1 ends the display below the row, bit 0 the transfer. It takes the
    /// place of an attribute, at a column that does not exist.
    fn special_control(&self, text: &[u8]) -> Option<u8> {
        let geometry = self.crtc.geometry();
        let stride = geometry.bytes_per_row();
        let row = text.len().checked_sub(1)? / stride;
        if !text.len().is_multiple_of(stride) {
            return None;
        }
        text[row * stride + usize::from(geometry.columns)..]
            .as_chunks::<2>()
            .0
            .iter()
            .find(|pair| pair[0] & 0x7f == SPECIAL_CONTROL)
            .map(|pair| pair[1])
    }

    fn read_text_dma(&self, address: u16) -> u8 {
        let address = usize::from(address);
        if address >= 0xf000 {
            self.text_ram[address - 0xf000]
        } else {
            self.main_ram[address]
        }
    }

    fn text_dma(&mut self, at: GuestTick) {
        let wait = 4;
        self.dma_next = None;
        if let Some(transfer) = self.dma.request_text_byte(wait) {
            self.text.push(self.read_text_dma(transfer.address()));
            self.dma.complete_text_byte(transfer);
            let control = self.special_control(&self.text).unwrap_or(0);
            if control & 2 != 0 {
                let end = self.text.len() as u32;
                self.additions.0.text_end.get_or_insert(end);
            }
            // The CRTC asks for no more than its screen. Either way, the next
            // frame goes on from here.
            if control & 1 != 0 || self.text.len() >= self.crtc.geometry().bytes_per_frame() {
                return;
            }
            let half_period = u64::from(transfer.cpu_wait_tstates())
                * self.profile.main_cpu_clock.guest_ticks_per_tstate();
            self.dma_next = at.checked_advance(2 * half_period);
        }
    }

    /// Below C000h, V1H and V2 have no scanline-dependent WAIT or text DMA.
    pub(crate) fn stable_ram_wait(&self) -> bool {
        !self.basic.standard_speed_waits()
    }

    /// Whether the WAIT of `address` stays the same until the devices catch up
    /// (in modes with a `stable_ram_wait`, even after that) or the main CPU
    /// writes to a port. That of graphics memory follows the retrace.
    pub(crate) fn is_wait_steady(&self, address: u16) -> bool {
        address < 0xc000 || !self.graphics_selected()
    }

    pub(crate) fn ram_read_wait(&self) -> u64 {
        u64::from(self.profile.main_cpu_clock == CpuClock::Mhz8)
            + u64::from(self.profile.memory_wait)
    }

    #[inline]
    pub(crate) fn wait(&self, cycle: BusCycle) -> u64 {
        let (address, read, m1) = match cycle {
            BusCycle::OpcodeFetch(address) => (address, true, true),
            BusCycle::MemoryRead(address) => (address, true, false),
            BusCycle::MemoryWrite { address, .. } => (address, false, false),
            _ => return 0,
        };
        let fast = self.profile.main_cpu_clock == CpuClock::Mhz8;
        let dip = self.profile.memory_wait;
        // Low memory in V1H/V2 is independent of the displayed plane,
        // retrace and the graphics bus hold.
        if address < 0xc000 && self.stable_ram_wait() {
            return if fast || read {
                self.ram_read_wait()
            } else {
                0
            };
        }
        let graphics = self.graphics_selected();
        let active = self.port31 & 8 != 0 && !self.crtc.vertical_retrace();
        let held = active && self.port40 & 0x10 == 0 && self.basic.standard_speed_waits();
        let tvram = self.text_selected(address) && !graphics;
        let busy_gvram = match (fast, self.profile.monitor) {
            (true, Monitor::Khz24) => 141,
            (true, Monitor::Khz15) => 90,
            (false, Monitor::Khz24) => 114,
            (false, Monitor::Khz15) => 68,
        };
        let base = if graphics && address >= 0xc000 {
            if held {
                busy_gvram
            } else if fast {
                if active { 5 } else { 3 }
            } else if active {
                2
            } else {
                u64::from(dip && read && self.port31 & 8 == 0)
            }
        } else if fast {
            1 + u64::from(if tvram { read } else { dip })
        } else {
            u64::from(dip && read)
        };
        let fetch = u64::from(m1 && !fast && !dip && (self.basic.standard_speed_waits() || tvram));
        base + fetch
            + if m1 && held && graphics {
                busy_gvram * 3 / 10
            } else {
                0
            }
    }
}

/// The position of an attribute pair that is a special control character.
pub(crate) const SPECIAL_CONTROL: u8 = 0x60;

/// The FA decodes some old ports only in part, so that they repeat.
fn decoded_main_port(port: u16) -> u8 {
    match port as u8 {
        0x10..=0x1f => 0x10,
        port @ 0x20..=0x2f => port & 0x21,
        port => port,
    }
}

/// Main-CPU ports that only report keys, the calendar, sound flags or the
/// CRTC. Port 40h changes at a scanline or with the calendar's output.
pub(crate) fn is_status_port(port: u16) -> bool {
    matches!(port as u8, 0..=0x0e | 0x40 | 0x44 | 0x46 | 0x51)
}

/// Main-CPU ports of the sound chip and the calendar, which can move
/// `Deadlines::input_change`.
pub(crate) fn moves_input_change(port: u16) -> bool {
    matches!(decoded_main_port(port), 0x10 | 0x40 | 0x44..=0x47)
}

fn pio_port(port: u8) -> Port {
    [Port::A, Port::B, Port::C, Port::Control][usize::from(port & 3)]
}

fn beep_at(control: u8, tick: GuestTick) -> i16 {
    (if control & 0x20 != 0 {
        let square = (u128::from(tick.value()) * 4800 / u128::from(GUEST_HZ)) & 1;
        if square == 0 { 1024 } else { -1024 }
    } else {
        0
    }) + if control & 0x80 != 0 { 512 } else { 0 }
}

fn main_ram_at_power_on() -> Box<[u8]> {
    let mut ram = vec![0; MachineProfile::MAIN_RAM_BYTES].into_boxed_slice();
    for (address, byte) in ram.iter_mut().enumerate() {
        let page = address >> 8;
        let source = if page >= 128 { 255 - page } else { page };
        let bank = source & 63;
        let high = bank & 0x0d == 1
            || bank & 0x0d == 12
            || (bank & 15 == 5 && bank & 0x20 == 0)
            || (bank & 15 == 10 && bank & 0x30 != 0);
        let offset = address & 255;
        *byte = if high ^ (source >= 64) ^ (offset & 0x10 != 0) ^ (offset & 0x40 != 0) {
            0xff
        } else {
            0
        };
    }
    ram[0xff00..0xffff].fill(0xff);
    ram[0xffff] = 0;
    ram[0xe6c0..0xe6c3].copy_from_slice(&[1, 0, 1]);
    // BASIC's stack base, which a disk boot leaves unset. テニスフリーク keeps a
    // marker at FFFF over a RESET, and a stack from 0000 would overwrite it.
    ram[0xeb07..0xeb09].fill(0xff);
    ram
}

/// F000-FFFF is read from this RAM from the first instruction on, so it ends
/// like main RAM: FF00-FFFE are 0xFF and FFFF is 0. Bubilator88Core puts this
/// tail in main RAM only, where its own text RAM hides it. The IPL of
/// 天使たちの午後2 clears RAM and restarts when FFF8-FFFF are not all zero.
fn text_ram_at_power_on() -> Box<[u8]> {
    let mut ram = vec![0; MachineProfile::TEXT_RAM_BYTES].into_boxed_slice();
    let last = ram.len() - 1;
    ram[last - 0xff..last].fill(0xff);
    ram
}

fn fill_sub_ram(ram: &mut [u8]) {
    let classes = [
        0, 1, 0, 1, 0, 3, 0, 0, 0, 0, 1, 0, 1, 0, 1, 0, 0, 1, 0, 1, 0, 0, 0, 0, 0, 0, 1, 0, 1, 0,
        1, 0, 1, 0, 1, 0, 1, 0, 1, 1, 1, 1, 1, 1, 0, 1, 0, 1, 1, 0, 1, 0, 1, 0, 1, 1, 1, 1, 3, 1,
        0, 1, 0, 1, 1, 0, 1, 0, 1, 2, 1, 1, 1, 1, 0, 1, 0, 1, 0, 1, 1, 0, 1, 0, 1, 1, 1, 1, 1, 1,
        0, 1, 0, 1, 0, 1,
    ];
    for (offset, byte) in ram[0x2000..].iter_mut().enumerate() {
        let stripe = (offset >> 4) & 15;
        let mask = [0xf0, 0x0f, 0xff, 0][classes[offset >> 8]];
        *byte = (if (stripe ^ (stripe >> 2)) & 1 == 0 {
            0
        } else {
            0xff
        }) ^ mask;
    }
}
