//! YM2608 ADPCM data port and Delta-N playback.

use std::num::NonZeroU64;

const RAM_SIZE: usize = 256 * 1024;
const RAM_MASK: usize = RAM_SIZE - 1;
const BASE_PERIOD: u64 = 144;
// An x1 DRAM moves a byte one bit at a time (manual, $01 and the address table).
const X1_DRAM_ACCESSES: u64 = 8;
const PHASE_RANGE: u32 = 1 << 16;
const EOS: u8 = 0x04;
const BRDY: u8 = 0x08;
const PCM_BUSY: u8 = 0x20;
const STEP_SCALE: [i32; 8] = [57, 57, 57, 57, 77, 102, 128, 153];
const FADE_SAMPLES: i32 = 32;
const MIX_GAIN_NUMERATOR: i32 = 31;
const MIX_GAIN_DENOMINATOR: i32 = 20;

#[derive(bincode::Encode, bincode::Decode, Clone, Copy, Debug, Default, Eq, PartialEq)]
enum Mode {
    #[default]
    Idle,
    ReadRam,
    WriteRam,
    PlayRam,
    PlayCpu,
}

#[derive(bincode::Encode, bincode::Decode, Debug)]
struct Decoder {
    predictor: i32,
    step: i32,
}

impl Default for Decoder {
    fn default() -> Self {
        Self {
            predictor: 0,
            step: 127,
        }
    }
}

impl Decoder {
    fn decode(&mut self, nibble: u8) -> i32 {
        let magnitude = i32::from(nibble & 7);
        let difference = (2 * magnitude + 1) * self.step / 8;
        let signed = if nibble & 8 == 0 {
            difference
        } else {
            -difference
        };
        self.predictor = (self.predictor + signed).clamp(-32768, 32767);
        self.step = (self.step * STEP_SCALE[magnitude as usize] / 64).clamp(127, 24576);
        self.predictor
    }
}

#[derive(bincode::Encode, bincode::Decode, Debug)]
pub(super) struct Adpcm {
    pub(super) ram: Box<[u8]>,
    mode: Mode,
    control: u8,
    enabled: u8,
    flags: u8,
    ready: bool,
    start: usize,
    stop: usize,
    limit: usize,
    address: usize,
    transfer_started: bool,
    x1_dram: bool,
    exhausted: bool,
    dummy_reads: u8,
    transfer: Option<(u64, u8)>,
    decoder: Decoder,
    cpu_byte: Option<u8>,
    low_nibble: Option<u8>,
    playing: bool,
    target: Option<i32>,
    previous: i32,
    previous_tick_sample: i32,
    tick_sample: i32,
    last_sample: i32,
    fade_remaining: i32,
    base_phase: u64,
    phase: u32,
    delta_n: u32,
}

impl Default for Adpcm {
    fn default() -> Self {
        Self {
            ram: vec![0; RAM_SIZE].into_boxed_slice(),
            mode: Mode::Idle,
            control: 0,
            enabled: 0,
            flags: 0,
            ready: false,
            start: 0,
            stop: 3,
            limit: RAM_MASK,
            address: 0,
            transfer_started: false,
            x1_dram: false,
            exhausted: false,
            dummy_reads: 0,
            transfer: None,
            decoder: Decoder::default(),
            cpu_byte: None,
            low_nibble: None,
            playing: false,
            target: None,
            previous: 0,
            previous_tick_sample: 0,
            tick_sample: 0,
            last_sample: 0,
            fade_remaining: 0,
            base_phase: 0,
            phase: 0,
            delta_n: 0,
        }
    }
}

impl Adpcm {
    pub(super) fn flags(&self) -> u8 {
        self.flags
    }

    pub(super) fn status(&self) -> u8 {
        self.flags | if self.playing { PCM_BUSY } else { 0 }
    }

    /// The half cycles after which playback or a memory transfer may next
    /// change the status without a register access. It is never too late, and
    /// it is exact for RAM playback that does not wrap around.
    pub(super) fn half_cycles_until_status_change(&self) -> Option<u64> {
        let transfer = self.transfer.map(|(remaining, _)| remaining);
        let playback = if self.playing {
            self.playback_until_change()
        } else {
            None
        };
        transfer.into_iter().chain(playback).min()
    }

    fn playback_until_change(&self) -> Option<u64> {
        self.target?;
        // Nibbles that can still be taken before the status may change.
        let nibbles = match self.mode {
            Mode::PlayRam if self.control & 0x10 != 0 => return None,
            Mode::PlayRam => {
                let bytes = if self.exhausted {
                    0
                } else if self.address <= self.stop
                    && !(self.address..self.stop).contains(&self.limit)
                {
                    self.stop - self.address + 1
                } else {
                    1
                };
                2 * bytes as u64 + u64::from(self.low_nibble.is_some())
            }
            _ => 0,
        };
        // Each phase overflow takes a nibble; the one after the last ends it.
        // DELTA-N is below the phase range, so a clock overflows at most once.
        let phase = (nibbles + 1) * u64::from(PHASE_RANGE) - u64::from(self.phase);
        let delta_n = NonZeroU64::new(u64::from(self.delta_n))?;
        let clocks = phase.div_ceil(delta_n.get());
        Some(clocks * BASE_PERIOD - self.base_phase)
    }

    pub(super) fn has_audio(&self) -> bool {
        self.playing || self.fade_remaining != 0
    }

    pub(super) fn flag_control(&mut self, value: u8) {
        if value & 0x80 != 0 {
            self.flags = 0;
        } else {
            self.enabled = !value & (EOS | BRDY);
            self.flags &= self.enabled;
            if self.ready && (self.mode != Mode::PlayCpu || !self.playing) {
                self.flags |= self.enabled & BRDY;
            }
        }
    }

    fn set_ready(&mut self, ready: bool) {
        self.ready = ready;
        self.flags &= !BRDY;
        if ready {
            self.flags |= self.enabled & BRDY;
        }
    }

    fn set_eos(&mut self) {
        self.flags |= self.enabled & EOS;
    }

    pub(super) fn write(&mut self, address: u8, registers: &[u8; 256]) {
        let value = registers[usize::from(address)];
        match address {
            0 => self.write_control(value, registers),
            1..=5 | 12 | 13 => self.update_addresses(registers),
            8 => self.write_port(value, registers[1] & 1 != 0),
            9 | 10 => self.delta_n = u32::from(u16::from_le_bytes([registers[9], registers[10]])),
            _ => {}
        }
    }

    fn update_addresses(&mut self, registers: &[u8; 256]) {
        self.x1_dram = registers[1] & 3 == 0;
        let unit = if self.x1_dram { 4 } else { 32 };
        let block =
            |index| usize::from(u16::from_le_bytes([registers[index], registers[index + 1]]));
        self.start = (block(2) * unit) & RAM_MASK;
        self.stop = (block(4) * unit + unit - 1) & RAM_MASK;
        self.limit = (block(12) * unit + unit - 1) & RAM_MASK;
        if matches!(self.mode, Mode::ReadRam | Mode::WriteRam) && !self.transfer_started {
            self.address = self.start;
        }
    }

    fn write_control(&mut self, value: u8, registers: &[u8; 256]) {
        let old = std::mem::replace(&mut self.control, value);
        let mode = if value & 1 != 0 && (old | value) & 0x20 != 0 {
            Mode::Idle
        } else {
            match value & 0xe0 {
                0x20 => Mode::ReadRam,
                0x60 => Mode::WriteRam,
                0xa0 => Mode::PlayRam,
                0x80 => Mode::PlayCpu,
                _ => Mode::Idle,
            }
        };
        if mode == self.mode && matches!(mode, Mode::PlayRam | Mode::PlayCpu) {
            return;
        }
        self.mode = mode;
        self.stop();
        self.transfer_started = false;
        self.exhausted = false;
        self.dummy_reads = if mode == Mode::ReadRam { 2 } else { 0 };
        self.transfer = None;
        self.cpu_byte = None;
        self.set_ready(false);
        self.update_addresses(registers);
        if mode == Mode::PlayRam && old & 0x80 == 0 && registers[1] & 1 == 0 {
            self.address = self.start;
            self.begin();
        } else if matches!(mode, Mode::PlayCpu | Mode::ReadRam | Mode::WriteRam) {
            self.set_ready(true);
        }
    }

    fn following_address(&self) -> usize {
        if self.address == self.limit {
            0
        } else {
            (self.address + 1) & RAM_MASK
        }
    }

    fn schedule_transfer(&mut self, flags: u8) {
        self.set_ready(false);
        // Model transfer completion after one OPNA service interval per access.
        // A program may reset the flags right after the access (怨霊戦記), so
        // an x1 DRAM byte must still be in progress then to raise BRDY.
        let accesses = if self.x1_dram { X1_DRAM_ACCESSES } else { 1 };
        self.transfer = (flags != 0).then_some((BASE_PERIOD * accesses, flags));
    }

    pub(super) fn read_port(&mut self, rom: bool) -> u8 {
        if self.mode != Mode::ReadRam || self.exhausted {
            return 0;
        }
        let byte = if self.dummy_reads != 0 {
            self.dummy_reads -= 1;
            0
        } else {
            self.transfer_started = true;
            let byte = if rom { 0xff } else { self.ram[self.address] };
            if self.address == self.stop {
                self.exhausted = true;
                self.schedule_transfer(EOS);
                return byte;
            }
            self.address = self.following_address();
            byte
        };
        // The final two bytes are read without waiting for BRDY.
        let more_ready = self.dummy_reads != 0
            || (self.address != self.stop && self.following_address() != self.stop);
        self.schedule_transfer(if more_ready { BRDY } else { 0 });
        byte
    }

    fn write_port(&mut self, byte: u8, rom: bool) {
        match self.mode {
            Mode::WriteRam if !self.exhausted && !rom => {
                self.transfer_started = true;
                self.ram[self.address] = byte;
                if self.address == self.stop {
                    self.exhausted = true;
                    self.schedule_transfer(BRDY | EOS);
                } else {
                    self.address = self.following_address();
                    self.schedule_transfer(BRDY);
                }
            }
            Mode::PlayCpu if self.cpu_byte.is_none() => {
                self.set_ready(false);
                self.cpu_byte = Some(byte);
                if !self.playing {
                    self.begin();
                }
            }
            _ => {}
        }
    }

    fn begin(&mut self) {
        self.decoder = Decoder::default();
        self.low_nibble = None;
        self.previous = 0;
        self.previous_tick_sample = 0;
        self.tick_sample = 0;
        self.last_sample = 0;
        self.fade_remaining = 0;
        self.phase = 0;
        self.base_phase = 0;
        self.playing = true;
        self.flags &= !EOS;
        self.target = self.next_sample();
    }

    fn stop(&mut self) {
        if self.playing && self.last_sample != 0 {
            self.fade_remaining = FADE_SAMPLES;
        }
        self.playing = false;
    }

    fn next_sample(&mut self) -> Option<i32> {
        let nibble = if let Some(low) = self.low_nibble.take() {
            if self.mode == Mode::PlayCpu && self.cpu_byte.is_none() {
                self.set_ready(true);
            }
            low
        } else {
            let byte = match self.mode {
                Mode::PlayRam => {
                    if self.exhausted {
                        if self.control & 0x10 == 0 {
                            return None;
                        }
                        self.address = self.start;
                        self.exhausted = false;
                        self.decoder = Decoder::default();
                    }
                    let byte = self.ram[self.address];
                    if self.address == self.stop {
                        self.exhausted = true;
                    } else {
                        self.address = self.following_address();
                    }
                    byte
                }
                Mode::PlayCpu => self.cpu_byte.take()?,
                _ => return None,
            };
            self.low_nibble = Some(byte & 15);
            byte >> 4
        };
        Some(self.decoder.decode(nibble))
    }

    pub(super) fn advance(&mut self, cycles: u128) {
        if let Some((remaining, flags)) = self.transfer {
            if cycles >= u128::from(remaining) {
                self.transfer = None;
                self.set_ready(flags & BRDY != 0);
                if flags & EOS != 0 {
                    self.set_eos();
                }
            } else {
                self.transfer = Some((remaining - cycles as u64, flags));
            }
        }
        if !self.playing {
            return;
        }
        let total = u128::from(self.base_phase) + cycles;
        self.base_phase = (total % u128::from(BASE_PERIOD)) as u64;
        let clocks = (total / u128::from(BASE_PERIOD)) as u64;
        let clocks = if self.delta_n == 0 {
            clocks.min(2)
        } else {
            clocks
        };
        for _ in 0..clocks {
            let Some(target) = self.target else {
                self.previous_tick_sample = self.tick_sample;
                break;
            };
            self.phase += self.delta_n;
            if self.phase >= PHASE_RANGE {
                self.phase -= PHASE_RANGE;
                self.previous = target;
                self.target = self.next_sample();
                if self.target.is_none() {
                    if self.mode == Mode::PlayRam {
                        self.stop();
                        self.set_eos();
                        break;
                    }
                    self.phase = 0;
                    // Hold the last sample and retry at the next nibble boundary.
                    self.target = Some(target);
                }
            }
            let target = self.target.unwrap_or(self.previous);
            let span = i64::from(target - self.previous) * i64::from(self.phase);
            self.previous_tick_sample = self.tick_sample;
            self.tick_sample = self.previous + (span >> 16) as i32;
        }
    }

    pub(super) fn sample(&mut self, registers: &[u8; 256]) -> [i32; 2] {
        let volume = if self.playing {
            // Resample the native output without advancing the decoder.
            let span = self.tick_sample - self.previous_tick_sample;
            let pcm =
                self.previous_tick_sample + span * self.base_phase as i32 / BASE_PERIOD as i32;
            let sample = pcm * i32::from(registers[11]) / 510;
            self.last_sample = (sample * MIX_GAIN_NUMERATOR
                + sample.signum() * (MIX_GAIN_DENOMINATOR / 2))
                / MIX_GAIN_DENOMINATOR;
            self.last_sample
        } else if self.fade_remaining > 0 {
            let sample = self.last_sample * self.fade_remaining / FADE_SAMPLES;
            self.fade_remaining -= 1;
            sample
        } else {
            0
        };
        [0x80, 0x40].map(|pan| if registers[1] & pan != 0 { volume } else { 0 })
    }
}
