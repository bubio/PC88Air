//! OPN and OPNA register banks, timers, IRQ output and audio synthesis.

mod adpcm;
mod fm;
mod rhythm;
mod ssg;

use adpcm::Adpcm;
use fm::Fm;
use pc88_time::{ClockRatio, GuestTick};
use rhythm::Rhythm;
use ssg::Ssg;
use std::num::NonZeroU32;

pub use rhythm::RhythmVoice;

const REFERENCE_HZ: u64 = 4_000_000;
pub const PCM_RATE_HZ: u64 = 48_000;

/// Selects the Yamaha sound chip presented to the guest.
#[derive(bincode::Encode, bincode::Decode, Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum SoundChip {
    Ym2203,
    #[default]
    Ym2608,
}

/// Stereo PCM at the guest tick when the sample is available.
#[derive(bincode::Encode, bincode::Decode, Clone, Copy, Debug, Eq, PartialEq)]
pub struct PcmSample {
    pub tick: GuestTick,
    pub left: i16,
    pub right: i16,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Bank {
    Main,
    Extended,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum IrqEdge {
    Asserted,
    Cleared,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ClockOverflow;

#[derive(bincode::Encode, bincode::Decode, Debug, Default)]
struct Timer {
    /// The period less the cycles until the overflow. As an `i64`, so it is
    /// negative while the count of a longer, earlier period goes on.
    elapsed: u64,
    running: bool,
    flag: bool,
    flag_enabled: bool,
}

impl Timer {
    fn configure(&mut self, running: bool, flag_enabled: bool, clear_flag: bool) {
        if running != self.running {
            self.elapsed = 0;
        }
        self.running = running;
        self.flag_enabled = flag_enabled;
        if clear_flag {
            self.flag = false;
        }
    }

    fn remaining(&self, period: u64) -> u64 {
        (period as i64).saturating_sub(self.elapsed as i64).max(0) as u64
    }

    fn set_remaining(&mut self, period: u64, remaining: u64) {
        self.elapsed = period.wrapping_sub(remaining);
    }

    fn advance(&mut self, cycles: u64, period: u64, unmasked: bool) -> bool {
        if !self.running || cycles == 0 {
            return false;
        }
        let remaining = self.remaining(period);
        if cycles < remaining {
            self.elapsed = self.elapsed.wrapping_add(cycles);
            return false;
        }
        if self.flag_enabled && unmasked {
            self.flag = true;
        }
        self.elapsed = (cycles - remaining) % period;
        true
    }
}

/// Sound-chip state independent of the host time and audio device.
#[derive(bincode::Encode, bincode::Decode, Debug)]
pub struct Opna {
    chip: SoundChip,
    register_banks: [[u8; 256]; 2],
    address: [u8; 2],
    clock_ratio: ClockRatio,
    timers: [Timer; 2],
    busy_ticks: u128,
    status_mask: u8,
    irq_control: u8,
    irq: bool,
    fm: Fm,
    ssg: Ssg,
    rhythm: Rhythm,
    adpcm: Adpcm,
    fm_prescaler: u64,
    ssg_prescaler: u64,
    tick: GuestTick,
    pcm_phase: u64,
    early_adpcm_sample: Option<[i32; 2]>,
}

// ADPCM resolves half cycles of the 4 MHz device clock.
struct AdpcmClock {
    interpolate_half_cycles: bool,
    position: u128,
}

impl AdpcmClock {
    fn new(ratio: ClockRatio) -> Self {
        Self {
            interpolate_half_cycles: ratio.numerator() < ratio.denominator().get(),
            position: u128::from(Self::half_cycle(ratio)),
        }
    }

    fn half_cycle(ratio: ClockRatio) -> bool {
        ratio.remainder() >= ratio.denominator().get().div_ceil(2)
    }

    fn pcm_position(&self, cycles: u64, pcm_phase: u64) -> u128 {
        // Evaluate the half cycle even when no guest tick lands on it.
        let earlier_half = self.interpolate_half_cycles && pcm_phase >= PCM_RATE_HZ / 2;
        u128::from(cycles) * 2 - u128::from(earlier_half)
    }

    fn advance_to(&mut self, position: u128) -> u128 {
        position - std::mem::replace(&mut self.position, position)
    }
}

impl Opna {
    /// Uses the machine's ratio to the fixed reference 4 MHz timer domain.
    pub fn new(clock_ratio: ClockRatio) -> Self {
        Self::with_chip(clock_ratio, SoundChip::Ym2608)
    }

    /// Uses the selected chip and the machine's ratio to the 4 MHz domain.
    pub fn with_chip(clock_ratio: ClockRatio, chip: SoundChip) -> Self {
        let mut register_banks = [[0; 256]; 2];
        register_banks[Bank::Extended as usize][0x0c..=0x0d].fill(0xff);
        Self {
            chip,
            register_banks,
            address: [0; 2],
            clock_ratio,
            timers: [Timer::default(), Timer::default()],
            busy_ticks: 0,
            status_mask: 0xe3,
            irq_control: 0x1f,
            irq: false,
            fm: Fm::default(),
            ssg: Ssg::default(),
            rhythm: Rhythm::default(),
            adpcm: Adpcm::default(),
            fm_prescaler: 6,
            ssg_prescaler: 4,
            tick: GuestTick::default(),
            pcm_phase: 0,
            early_adpcm_sample: None,
        }
    }

    pub fn select_address(&mut self, bank: Bank, address: u8) {
        if self.chip == SoundChip::Ym2203 && bank == Bank::Extended {
            return;
        }
        self.address[bank as usize] = address;
        self.mark_fm_busy(address, 17);
        if bank == Bank::Main {
            let prescalers = match address {
                0x2d => Some((6, 4)),
                0x2e => Some((3, 2)),
                0x2f => Some((2, 1)),
                _ => None,
            };
            if let Some((fm, ssg)) = prescalers {
                self.fm.retune(fm * 6);
                let remaining = self.timers_remaining().map(|cycles| {
                    // Round the count as X88000M does, in half cycles.
                    (2 * cycles * fm / self.fm_prescaler).div_ceil(2)
                });
                self.fm_prescaler = fm;
                self.set_timers_remaining(remaining);
                self.ssg_prescaler = ssg;
            }
        }
    }

    /// Takes over the ADPCM RAM, which survives the RESET key but not a power cycle.
    pub fn preserve_adpcm_ram_from(&mut self, previous: &mut Self) {
        std::mem::swap(&mut self.adpcm.ram, &mut previous.adpcm.ram);
    }

    /// Installs verified stereo PCM at its source rate. Empty PCM removes the voice.
    pub fn set_rhythm_sample(
        &mut self,
        voice: RhythmVoice,
        rate: NonZeroU32,
        frames: impl Into<Box<[[i16; 2]]>>,
    ) {
        self.rhythm.set_sample(voice, rate, frames.into());
    }

    /// Reads the selected register and advances the ADPCM data port when selected.
    pub fn read_data(&mut self, bank: Bank) -> u8 {
        let address = self.address[bank as usize];
        if self.chip == SoundChip::Ym2203 && (bank == Bank::Extended || address > 0x0d) {
            return 0xff;
        }
        match (bank, address) {
            (Bank::Main, 0x0e | 0x0f) => 0xff,
            (Bank::Main, 0xff) => 1,
            (Bank::Extended, 8) => {
                let rom = self.register_banks[Bank::Extended as usize][1] & 1 != 0;
                let value = self.adpcm.read_port(rom);
                self.update_irq();
                value
            }
            _ => self.register_banks[bank as usize][usize::from(address)],
        }
    }

    pub fn write_data(&mut self, bank: Bank, value: u8) -> Option<IrqEdge> {
        let address = self.address[bank as usize];
        if self.chip == SoundChip::Ym2203 && bank == Bank::Extended {
            return None;
        }
        // A running timer takes a new period from its next overflow.
        let remaining =
            (bank == Bank::Main && matches!(address, 0x24..=0x26)).then(|| self.timers_remaining());
        self.register_banks[bank as usize][usize::from(address)] = value;
        if let Some(remaining) = remaining {
            self.set_timers_remaining(remaining);
        }
        self.mark_fm_busy(address, if address < 0xa0 { 83 } else { 47 });
        if self.chip == SoundChip::Ym2203 && matches!(address, 0x22 | 0x29 | 0xb4..=0xb6) {
            return None;
        }
        if bank == Bank::Main && address <= 13 {
            self.ssg
                .write(address, &self.register_banks[Bank::Main as usize]);
        }
        self.fm.write(bank, address, value, self.fm_prescaler * 6);
        if self.chip == SoundChip::Ym2608 {
            match bank {
                Bank::Main => self.rhythm.write(address, value),
                Bank::Extended => self
                    .adpcm
                    .write(address, &self.register_banks[Bank::Extended as usize]),
            }
        }
        match (bank, address) {
            (Bank::Main, 0x27) => {
                self.timers[0].configure(value & 1 != 0, value & 4 != 0, value & 0x10 != 0);
                self.timers[1].configure(value & 2 != 0, value & 8 != 0, value & 0x20 != 0);
            }
            (Bank::Main, 0x29) => self.irq_control = value,
            (Bank::Extended, 0x10) => {
                self.adpcm.flag_control(value);
                let clear_flags = if value & 0x80 == 0 {
                    self.status_mask = !(value & 0x1f);
                    value
                } else {
                    3
                };
                for (index, timer) in self.timers.iter_mut().enumerate() {
                    if clear_flags & (1 << index) != 0 {
                        timer.flag = false;
                    }
                }
            }
            _ => {}
        }
        self.update_irq()
    }

    pub fn read_status(&self, bank: Bank) -> u8 {
        if self.chip == SoundChip::Ym2203 && bank == Bank::Extended {
            return 0xff;
        }
        let busy = if self.busy_ticks != 0 { 0x80 } else { 0 };
        let status = self.timer_flags() | busy;
        match bank {
            Bank::Main => status,
            Bank::Extended => (status | self.adpcm.status()) & self.status_mask,
        }
    }

    /// Whether both status registers stay the same until the next flag change
    /// or register write. The busy flag also clears with time.
    pub fn status_is_stable(&self) -> bool {
        self.busy_ticks == 0
    }

    fn mark_fm_busy(&mut self, address: u8, chip_clocks: u128) {
        if !(0x21..=0xb6).contains(&address) {
            return;
        }
        let multiplier = if self.chip == SoundChip::Ym2608 { 2 } else { 1 };
        let master_clock_numerator = u128::from(self.clock_ratio.numerator()) * multiplier;
        let duration = if master_clock_numerator == 0 {
            u128::MAX
        } else {
            (chip_clocks * u128::from(self.clock_ratio.denominator().get()))
                .div_ceil(master_clock_numerator)
        };
        self.busy_ticks = self.busy_ticks.max(duration);
    }

    pub fn irq(&self) -> bool {
        self.irq
    }

    /// Advances from elapsed guest time and discards elapsed audio samples.
    ///
    /// # Errors
    ///
    /// Returns `ClockOverflow` if the timestamp or converted cycle count would overflow.
    pub fn advance_ticks(&mut self, ticks: u64) -> Result<Option<IrqEdge>, ClockOverflow> {
        let (_, ratio, cycles) = self.advance_clock(ticks)?;
        let mut adpcm_clock = AdpcmClock::new(ratio);
        let mut elapsed = 0;
        // ADPCM decay depends on the last PCM sample, including discarded samples.
        while elapsed < cycles && self.adpcm.has_audio() {
            let (step, sample_due) = self.advance_toward_sample(cycles - elapsed);
            elapsed += step;
            if sample_due {
                self.sample_adpcm(&mut adpcm_clock, elapsed);
                self.rhythm.advance(1);
            }
        }
        let remaining = cycles - elapsed;
        if remaining != 0 {
            self.early_adpcm_sample = None;
        }
        let phase = u128::from(self.pcm_phase) + u128::from(remaining) * u128::from(PCM_RATE_HZ);
        let samples = phase / u128::from(REFERENCE_HZ);
        self.rhythm.advance(samples);
        self.ssg
            .advance_pcm(samples, self.ssg_prescaler * 4, self.chip);
        self.pcm_phase = (phase % u128::from(REFERENCE_HZ)) as u64;
        self.advance_device(remaining);
        self.finish_adpcm_advance(&mut adpcm_clock, cycles);
        Ok(self.update_irq())
    }

    /// Advances the chip and emits 48 kHz stereo samples through `output`.
    ///
    /// Advance to the tick of a register write before applying it. Samples due
    /// through that tick use the state before the write.
    ///
    /// # Errors
    ///
    /// Returns `ClockOverflow` if the timestamp or converted cycle count would overflow.
    pub fn advance_ticks_with_audio(
        &mut self,
        ticks: u64,
        mut output: impl FnMut(PcmSample),
    ) -> Result<Option<IrqEdge>, ClockOverflow> {
        let (start, ratio, cycles) = self.advance_clock(ticks)?;
        let mut adpcm_clock = AdpcmClock::new(ratio);
        let mut elapsed = 0;
        while elapsed < cycles {
            let (step, sample_due) = self.advance_toward_sample(cycles - elapsed);
            elapsed += step;
            if sample_due {
                // Invert the clock ratio to find the first guest tick that reaches this sample.
                let guest_offset = div_ceil(
                    u128::from(elapsed) * u128::from(ratio.denominator().get())
                        - u128::from(ratio.remainder()),
                    u128::from(ratio.numerator()),
                ) as u64;
                let [left, right] = self.fm.sample(self.chip, self.pcm_phase);
                let ssg = self.ssg.sample();
                let [rhythm_left, rhythm_right] = self.rhythm.sample();
                let [adpcm_left, adpcm_right] = self.sample_adpcm(&mut adpcm_clock, elapsed);
                self.rhythm.advance(1);
                output(PcmSample {
                    tick: GuestTick::new(start.value() + guest_offset),
                    left: pcm_value(left + ssg + rhythm_left + adpcm_left),
                    right: pcm_value(right + ssg + rhythm_right + adpcm_right),
                });
            }
        }
        self.finish_adpcm_advance(&mut adpcm_clock, cycles);
        Ok(self.update_irq())
    }

    fn sample_adpcm(&mut self, clock: &mut AdpcmClock, cycles: u64) -> [i32; 2] {
        if let Some(sample) = self.early_adpcm_sample.take() {
            return sample;
        }
        if !self.adpcm.has_audio() {
            return [0; 2];
        }
        self.adpcm
            .advance(clock.advance_to(clock.pcm_position(cycles, self.pcm_phase)));
        self.adpcm
            .sample(&self.register_banks[Bank::Extended as usize])
    }

    fn finish_adpcm_advance(&mut self, clock: &mut AdpcmClock, cycles: u64) {
        let half = AdpcmClock::half_cycle(self.clock_ratio);
        let remaining = clock.advance_to(u128::from(cycles) * 2 + u128::from(half));
        if remaining == 0 {
            return;
        }
        self.adpcm.advance(remaining);
        if half && self.pcm_phase >= REFERENCE_HZ - PCM_RATE_HZ / 2 {
            // A register write may precede publication at the shared PCM boundary.
            self.early_adpcm_sample = Some(
                self.adpcm
                    .sample(&self.register_banks[Bank::Extended as usize]),
            );
        }
    }

    fn advance_toward_sample(&mut self, cycles: u64) -> (u64, bool) {
        const { assert!(REFERENCE_HZ <= u32::MAX as u64) };
        let until_sample = ((REFERENCE_HZ - self.pcm_phase) as u32).div_ceil(PCM_RATE_HZ as u32);
        let step = cycles.min(u64::from(until_sample));
        self.advance_device(step);
        self.pcm_phase += step * PCM_RATE_HZ;
        let sample_due = self.pcm_phase >= REFERENCE_HZ;
        if sample_due {
            self.pcm_phase -= REFERENCE_HZ;
            self.ssg.advance_pcm(1, self.ssg_prescaler * 4, self.chip);
        }
        (step, sample_due)
    }

    fn advance_clock(&mut self, ticks: u64) -> Result<(GuestTick, ClockRatio, u64), ClockOverflow> {
        let next = self.tick.checked_advance(ticks).ok_or(ClockOverflow)?;
        let ratio = self.clock_ratio;
        let cycles = self.clock_ratio.advance(ticks).ok_or(ClockOverflow)?;
        let start = std::mem::replace(&mut self.tick, next);
        self.busy_ticks = self.busy_ticks.saturating_sub(u128::from(ticks));
        Ok((start, ratio, cycles))
    }

    /// Returns the guest ticks after which a timer overflow or an ADPCM flag
    /// change may first be observed, or `None` while only a register access can
    /// change the status flags.
    pub fn ticks_until_flag_change(&self) -> Option<u64> {
        let timers = self
            .timer_periods()
            .into_iter()
            .zip(&self.timers)
            .filter(|(_, timer)| timer.running)
            .map(|(period, timer)| 2 * timer.remaining(period).max(1));
        // ADPCM has already advanced through the half cycle in progress.
        let half = u64::from(AdpcmClock::half_cycle(self.clock_ratio));
        let adpcm = self.adpcm.half_cycles_until_status_change();
        let half_cycles = timers.chain(adpcm.map(|until| until + half)).min()?;
        // The fewest ticks whose converted time reaches `half_cycles`.
        let ratio = self.clock_ratio;
        let numerator = 2 * u128::from(ratio.numerator());
        if numerator == 0 {
            return None;
        }
        let needed = (u128::from(half_cycles) * u128::from(ratio.denominator().get()))
            .saturating_sub(2 * u128::from(ratio.remainder()));
        Some(
            u64::try_from(needed.div_ceil(numerator))
                .unwrap_or(u64::MAX)
                .max(1),
        )
    }

    fn timers_remaining(&self) -> [u64; 2] {
        let [a, b] = self.timer_periods();
        [self.timers[0].remaining(a), self.timers[1].remaining(b)]
    }

    /// Keeps the counts of the running timers across a change of their periods.
    fn set_timers_remaining(&mut self, remaining: [u64; 2]) {
        let periods = self.timer_periods();
        for ((timer, period), remaining) in self.timers.iter_mut().zip(periods).zip(remaining) {
            if timer.running {
                timer.set_remaining(period, remaining);
            }
        }
    }

    /// Timer A and timer B periods in reference cycles.
    fn timer_periods(&self) -> [u64; 2] {
        let registers = &self.register_banks[Bank::Main as usize];
        let a = u64::from(registers[0x24]) * 4 + u64::from(registers[0x25] & 3);
        let b = u64::from(registers[0x26]);
        [
            (1024 - a) * 12 * self.fm_prescaler,
            (256 - b) * 192 * self.fm_prescaler,
        ]
    }

    fn advance_device(&mut self, mut cycles: u64) {
        let [period, period_b] = self.timer_periods();
        let timer_a_tick = 12 * self.fm_prescaler;
        self.timers[1].advance(cycles, period_b, self.status_mask & 2 != 0);
        let registers = &self.register_banks[Bank::Main as usize];
        let csm = registers[0x27] & 0x80 != 0 && self.timers[0].running;
        while cycles > 0 {
            let overflow = csm.then(|| self.timers[0].remaining(period).max(1));
            let release = self.fm.csm_deadline();
            let step = cycles
                .min(overflow.unwrap_or(u64::MAX))
                .min(release.unwrap_or(u64::MAX));
            // Apply the CSM edge before synthesis on the same cycle.
            let edge = u64::from(overflow == Some(step) || release == Some(step));
            self.fm.advance(step - edge);
            self.fm.advance_csm_gate(step);
            if self.timers[0].advance(step, period, self.status_mask & 1 != 0) && csm {
                self.fm.csm_trigger(timer_a_tick);
            }
            if edge != 0 {
                self.fm.advance(edge);
            }
            cycles -= step;
        }
    }

    fn timer_flags(&self) -> u8 {
        u8::from(self.timers[0].flag) | (u8::from(self.timers[1].flag) << 1)
    }

    fn update_irq(&mut self) -> Option<IrqEdge> {
        let active =
            (self.timer_flags() | self.adpcm.flags()) & self.status_mask & self.irq_control != 0;
        let previous = std::mem::replace(&mut self.irq, active);
        match (previous, active) {
            (false, true) => Some(IrqEdge::Asserted),
            (true, false) => Some(IrqEdge::Cleared),
            _ => None,
        }
    }
}

/// Divides in 32 bits if it can, since 32-bit hosts divide wider values slowly.
fn div_ceil(dividend: u128, divisor: u128) -> u128 {
    match (u32::try_from(dividend), u32::try_from(divisor)) {
        (Ok(dividend), Ok(divisor)) => dividend.div_ceil(divisor).into(),
        _ => dividend.div_ceil(divisor),
    }
}

fn pcm_value(value: i32) -> i16 {
    value.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16
}

/// FNV-1a 64 over each value as little-endian `i64`, so a table built from
/// libm can be compared across hosts without another dependency.
#[cfg(test)]
pub(crate) fn table_digest(values: impl IntoIterator<Item = i64>) -> u64 {
    values
        .into_iter()
        .flat_map(i64::to_le_bytes)
        .fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3)
        })
}
