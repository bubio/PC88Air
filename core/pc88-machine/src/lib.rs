//! Host-independent PC-8801FA machine.

mod additions;
mod boot_rom;
mod bus;
mod compat_disk;
mod ext_ram;
mod media;
mod output;
mod profile;
mod scheduler;
mod watch;

pub use additions::Additions;
pub use bus::DiskRoute;
pub use media::{ContainerId, DiskMedia, ImageRef, MountStatus, MountedDisk};
pub use output::{Frame, PCM_RATE_HZ, PcmBlock};
pub use pc88_d88::D88Container;
pub use pc88_fdc::{Media, MediaError, Sector, SectorId, Track};
pub use pc88_keyboard::Key;
pub use pc88_opna::{PcmSample, RhythmVoice, SoundChip};
pub use pc88_rtc::Calendar;
pub use pc88_time::GuestTick;
pub use pc88_z80::{Registers, disassemble::DisassembledInstruction};
pub use profile::{
    BasicMode, CpuClock, GUEST_HZ, MachineProfile, Monitor, RomSet, SUB_CPU_HZ, SUBSTITUTE_KANJI,
};
pub use scheduler::{Cpu, RunError};
pub use watch::{MemoryLocation, MemoryRegion, WatchHit, WatchSpace, WriteWatch};

use std::num::NonZeroU32;

use bus::Bus;
use pc88_irq::Source;
use pc88_opna::ClockOverflow;
use pc88_video::RasterLine;
use pc88_z80::Z80;
use pc88_z80::bus::BusCycle;

/// A machine with no inserted disks.
#[derive(bincode::Encode, bincode::Decode, Clone, Copy, Debug, Default)]
pub struct EmptyMedia;

impl Media for EmptyMedia {
    fn needs_idle_notification(&self) -> bool {
        false
    }

    fn ready(&self, _: u8) -> bool {
        false
    }
    fn write_protected(&self, _: u8) -> bool {
        false
    }
    fn sector_count(&self, _: Track) -> usize {
        0
    }
    fn sector(&self, _: Track, _: usize) -> Option<Sector<'_>> {
        None
    }
    fn write_sector(&mut self, _: Track, _: usize, _: &[u8], _: bool) -> Result<(), MediaError> {
        Err(MediaError::MissingSector)
    }
    fn format_track(&mut self, _: Track, _: &[SectorId], _: u8) -> Result<(), MediaError> {
        Err(MediaError::MissingSector)
    }
}

#[derive(bincode::Encode, bincode::Decode, Debug)]
pub struct Machine<M = EmptyMedia> {
    bus: Bus<M>,
    main: Z80,
    sub: Option<Z80>,
    scheduler: scheduler::Scheduler,
}

impl Machine<DiskMedia> {
    /// Reinitializes both CPUs and their devices while retaining mounts and guest time.
    /// Passing no ROMs reuses the machine's currently loaded ROMs.
    pub fn reset(
        &mut self,
        profile: MachineProfile,
        basic: BasicMode,
        rom_boot: bool,
        roms: impl Into<Option<RomSet>>,
        preserve_ram: bool,
    ) {
        let roms = roms
            .into()
            .unwrap_or_else(|| std::mem::take(&mut self.bus.roms));
        let mut media = std::mem::take(&mut self.bus.media);
        media.finish_insertions();
        let mut next = Self::new(profile, basic, rom_boot, roms, media);
        next.bus.restore_reset_state(&mut self.bus, preserve_ram);
        next.scheduler.origin = next.tick();
        *self = next;
    }
}

impl<M: Media> Machine<M> {
    pub fn new(
        profile: MachineProfile,
        basic: BasicMode,
        rom_boot: bool,
        roms: RomSet,
        media: M,
    ) -> Self {
        let bus = Bus::new(profile, basic, rom_boot, roms, media);
        let sub = (bus.disk_route == DiskRoute::SubCpu).then(fa_reset_cpu);
        Self {
            bus,
            main: fa_reset_cpu(),
            sub,
            scheduler: scheduler::Scheduler::default(),
        }
    }

    pub fn profile(&self) -> MachineProfile {
        self.bus.profile
    }
    pub fn disk_route(&self) -> DiskRoute {
        self.bus.disk_route
    }
    pub fn roms(&self) -> &RomSet {
        &self.bus.roms
    }

    pub fn tick(&self) -> GuestTick {
        self.bus.tick
    }
    pub fn frame_count(&self) -> u64 {
        self.bus.frames
    }
    pub fn media(&self) -> &M {
        &self.bus.media
    }
    pub fn media_mut(&mut self) -> &mut M {
        &mut self.bus.media
    }
    pub fn main_cpu(&self) -> &Z80 {
        &self.main
    }
    pub fn sub_cpu(&self) -> Option<&Z80> {
        self.sub.as_ref()
    }

    pub fn set_calendar(&mut self, calendar: Calendar) -> bool {
        self.bus.set_calendar(calendar)
    }
    pub fn set_rhythm_sample(
        &mut self,
        voice: RhythmVoice,
        rate: NonZeroU32,
        frames: impl Into<Box<[[i16; 2]]>>,
    ) {
        self.bus.opna.set_rhythm_sample(voice, rate, frames);
    }
    pub fn set_key(&mut self, key: Key, pressed: bool) {
        self.bus.keyboard.set(key, pressed);
    }
    pub fn key_pressed(&self, key: Key) -> bool {
        self.bus.keyboard.pressed(key)
    }
    pub fn release_keys(&mut self) {
        self.bus.keyboard.release_all();
    }
    pub fn pending_main_irq(&self) -> Option<Source> {
        self.bus.irq.selected()
    }
    pub fn sub_irq(&self) -> bool {
        self.bus.fdc.irq()
    }
    /// Reports guest disk access for a zero-based unit.
    pub fn drive_busy(&self, unit: u8) -> bool {
        self.bus.drive_busy(unit)
    }

    /// Recent guest disk activity, including transfers shorter than a frame.
    pub fn drive_activity(&self, unit: u8) -> bool {
        self.drive_busy(unit)
            || self
                .bus
                .disk_activity
                .get(usize::from(unit))
                .copied()
                .flatten()
                .is_some_and(|tick| self.tick().value().saturating_sub(tick.value()) < GUEST_HZ / 8)
    }
    pub fn main_wait_tstates(&self, cycle: BusCycle) -> u64 {
        self.bus.wait(cycle)
    }

    pub fn read_main_memory(&mut self, address: u16) -> u8 {
        self.bus.read_main(address)
    }
    pub fn peek_main_memory(&self, address: u16) -> u8 {
        self.bus.peek_main(address)
    }
    /// Reads main-CPU memory by physical region without side effects.
    pub fn peek_region(&self, region: MemoryRegion, offset: usize) -> Option<u8> {
        self.bus.peek_region(region, offset)
    }

    /// Runs frames as `run_frames` does, stopping after the main-CPU
    /// instruction that first writes into a watch.
    ///
    /// # Errors
    ///
    /// Reports time overflow or a failing bus cycle.
    pub fn run_frames_watched(
        &mut self,
        frames: u64,
        watches: &[WriteWatch],
        emit: impl FnMut(PcmSample),
    ) -> Result<Option<WatchHit>, RunError> {
        // One frame at a time: a multi-frame run draws only its last frame,
        // and a stop before then would leave the screen undrawn.
        let mut emit = emit;
        self.watched(watches, |machine| {
            for _ in 0..frames {
                let start = machine.frame_count();
                machine.run_frames(1, &mut emit)?;
                if machine.bus.watches.hit.is_some() || machine.frame_count() == start {
                    break;
                }
            }
            Ok(())
        })
    }

    /// Steps the main CPU as `step_cpu` does and reports a watched write.
    ///
    /// # Errors
    ///
    /// Reports time overflow or a failing bus cycle.
    pub fn step_main_watched(
        &mut self,
        watches: &[WriteWatch],
        emit: impl FnMut(PcmSample),
    ) -> Result<Option<WatchHit>, RunError> {
        self.watched(watches, |machine| machine.step_cpu(Cpu::Main, emit))
    }

    fn watched(
        &mut self,
        watches: &[WriteWatch],
        run: impl FnOnce(&mut Self) -> Result<(), RunError>,
    ) -> Result<Option<WatchHit>, RunError> {
        self.bus.watches.arm(watches);
        let result = run(self);
        let hit = self.bus.watches.disarm();
        result?;
        Ok(hit.map(|hit| WatchHit {
            tick: self.tick().value(),
            frame: self.frame_count(),
            ..hit
        }))
    }
    pub fn peek_instruction(&self, cpu: Cpu) -> Option<DisassembledInstruction> {
        use pc88_z80::disassemble::disassemble;

        match cpu {
            Cpu::Main => Some(disassemble(self.main.registers.pc, |address| {
                self.bus.peek_main(address)
            })),
            Cpu::Sub => Some(disassemble(self.sub.as_ref()?.registers.pc, |address| {
                self.bus.read_sub(address)
            })),
        }
    }
    pub fn write_main_memory(&mut self, address: u16, value: u8) {
        self.bus.write_main(address, value);
    }
    pub fn read_sub_memory(&self, address: u16) -> u8 {
        self.bus.read_sub(address)
    }
    pub fn write_sub_memory(&mut self, address: u16, value: u8) {
        self.bus.write_sub(address, value);
    }
    pub fn read_main_port(&mut self, port: u16) -> u8 {
        self.bus.read_main_port(port)
    }
    pub fn write_main_port(&mut self, port: u16, value: u8) {
        self.bus.write_main_port(port, value);
    }
    pub fn read_sub_port(&mut self, port: u16) -> u8 {
        self.bus.read_sub_port(port, 0)
    }
    pub fn write_sub_port(&mut self, port: u16, value: u8) {
        self.bus.write_sub_port(port, value);
    }

    pub fn glyph_row(&self, code: u8, row: u8) -> u8 {
        self.bus.glyph(code, row)
    }
    pub fn graphics_line(&self, line: usize) -> Option<RasterLine> {
        self.bus
            .raster_mode()
            .and_then(|mode| self.bus.video.raster_line(line, mode))
    }
    pub fn text_dma_bytes(&self) -> &[u8] {
        &self.bus.text
    }
    /// The state that a decoded machine lacks and `restore_additions` returns.
    pub fn additions(&self) -> Additions {
        self.bus.additions.0
    }

    /// Completes a decoded machine. A state of version 1 has no additions and
    /// kept one background for both modes.
    pub fn restore_additions(&mut self, additions: Option<Additions>) {
        self.bus.additions.0 = additions.unwrap_or_else(|| Additions {
            digital_background: self.bus.video.colors().1,
            ..Additions::default()
        });
    }

    pub fn text_visible(&self) -> bool {
        self.bus.text_visible()
    }
    pub fn text_glyph(&self, column: usize, scanline: usize) -> Option<u8> {
        self.bus.text_glyph(column, scanline)
    }

    /// Advances device wiring without executing CPU instructions.
    ///
    /// # Errors
    ///
    /// Rejects time reversal or an unrepresentable clock conversion.
    pub fn advance_devices(
        &mut self,
        until: GuestTick,
        emit: impl FnMut(PcmSample),
    ) -> Result<(), ClockOverflow> {
        let delta = until
            .value()
            .checked_sub(self.tick().value())
            .ok_or(ClockOverflow)?;
        let origin = self
            .scheduler
            .origin
            .checked_advance(delta)
            .ok_or(ClockOverflow)?;
        self.bus.advance(until, emit)?;
        self.scheduler.origin = origin;
        Ok(())
    }
}

fn fa_reset_cpu() -> Z80 {
    let mut cpu = Z80::default();
    // Match the register seed of the pinned FA reference.
    cpu.registers.af = 0x0040;
    cpu.registers.sp = 0;
    cpu.registers.ix = u16::MAX;
    cpu.registers.iy = u16::MAX;
    cpu
}
