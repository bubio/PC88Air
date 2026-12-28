//! Three SSG tone channels with shared noise and envelope generators.

use std::sync::LazyLock;

use super::{PCM_RATE_HZ, REFERENCE_HZ, SoundChip};

const YM2203_SSG_CLOCK: u32 = 3_993_600;
const PCM_PHASE_UNIT: u64 = 1 << 16;

static VOLUME: LazyLock<[i32; 16]> = LazyLock::new(|| levels(3.0));
static ENVELOPE: LazyLock<[i32; 32]> = LazyLock::new(|| levels(1.5));

fn levels<const N: usize>(step_db: f64) -> [i32; N] {
    let mut table = [0; N];
    for (level, output) in table.iter_mut().enumerate().skip(1) {
        let db = (level as f64 - (N - 1) as f64) * step_db;
        *output = (8_000.0 * 10.0_f64.powf(db / 20.0)).round() as i32;
    }
    table
}

#[derive(bincode::Encode, bincode::Decode, Debug)]
struct Divider {
    period: u32,
    remaining: u32,
}

impl Default for Divider {
    fn default() -> Self {
        Self {
            period: 1,
            remaining: 1,
        }
    }
}

impl Divider {
    fn advance(&mut self, ticks: u64) -> u64 {
        if ticks < u64::from(self.remaining) {
            self.remaining -= ticks as u32;
            return 0;
        }
        let elapsed = ticks - u64::from(self.remaining);
        // 32-bit hosts divide `u64` slowly.
        if let Ok(elapsed) = u32::try_from(elapsed) {
            self.remaining = self.period - elapsed % self.period;
            return 1 + u64::from(elapsed / self.period);
        }
        let period = u64::from(self.period);
        self.remaining = self.period - (elapsed % period) as u32;
        1 + elapsed / period
    }
}

#[derive(bincode::Encode, bincode::Decode, Debug)]
struct Channel {
    tone: Divider,
    high: bool,
    volume: u8,
    use_envelope: bool,
}

impl Default for Channel {
    fn default() -> Self {
        Self {
            // Match the cleared period registers: a tone enabled before the
            // first period write stays silent.
            tone: Divider {
                period: 0,
                remaining: 1,
            },
            high: false,
            volume: 0,
            use_envelope: false,
        }
    }
}

#[derive(bincode::Encode, bincode::Decode, Debug)]
pub(super) struct Ssg {
    channels: [Channel; 3],
    noise: Divider,
    noise_bits: u32,
    envelope: Divider,
    level: i8,
    direction: i8,
    shape: u8,
    holding: bool,
    mixer: u8,
    clock_remainder: u64,
}

impl Default for Ssg {
    fn default() -> Self {
        Self {
            channels: std::array::from_fn(|_| Channel::default()),
            noise: Divider {
                period: 2,
                remaining: 1,
            },
            noise_bits: 0x1ffff,
            envelope: Divider::default(),
            level: 0,
            direction: -1,
            shape: 0,
            holding: true,
            mixer: 0,
            clock_remainder: 0,
        }
    }
}

impl Ssg {
    pub(super) fn write(&mut self, address: u8, registers: &[u8; 256]) {
        let value = registers[usize::from(address)];
        match address {
            0..=5 => {
                let index = usize::from(address / 2);
                let channel = &mut self.channels[index];
                channel.tone.period = u32::from(u16::from_le_bytes([
                    registers[index * 2],
                    registers[index * 2 + 1] & 15,
                ]));
            }
            6 => self.noise.period = u32::from((value & 31).max(1)) * 2,
            7 => self.mixer = value,
            8..=10 => {
                let channel = &mut self.channels[usize::from(address - 8)];
                channel.volume = value & 15;
                channel.use_envelope = value & 16 != 0;
            }
            11 => {
                self.envelope.period = ((self.envelope.period & 0xff00) | u32::from(value)).max(1);
            }
            12 => {
                self.envelope.period =
                    ((self.envelope.period & 0xff) | (u32::from(value) << 8)).max(1);
            }
            13 => {
                self.shape = value & 15;
                let attack = self.shape & 4 != 0;
                self.direction = if attack { 1 } else { -1 };
                self.level = if attack { 0 } else { 31 };
                self.envelope.remaining = self.envelope.period;
                self.holding = false;
            }
            _ => {}
        }
    }

    pub(super) fn advance_pcm(&mut self, frames: u128, divider: u64, chip: SoundChip) {
        // Match X88000M's fixed-point SSG phase at the PCM boundary.
        let clock = match chip {
            SoundChip::Ym2203 => YM2203_SSG_CLOCK,
            SoundChip::Ym2608 => REFERENCE_HZ as u32,
        };
        // `PCM_PHASE_UNIT / PCM_RATE_HZ` in lowest terms, so 32 bits suffice.
        const { assert!(PCM_PHASE_UNIT * 375 == PCM_RATE_HZ * 512) };
        let step = clock / divider as u32 * 512 / 375;
        let total = frames * u128::from(step) + u128::from(self.clock_remainder);
        let ticks = (total / u128::from(PCM_PHASE_UNIT)) as u64;
        self.clock_remainder = (total % u128::from(PCM_PHASE_UNIT)) as u64;
        if ticks == 0 {
            return;
        }
        for channel in &mut self.channels {
            if channel.tone.period == 0 {
                channel.high = false;
                channel.tone.remaining = 1;
            } else {
                channel.high ^= channel.tone.advance(ticks) & 1 != 0;
            }
        }
        // The nonzero 17-bit LFSR repeats after 2^17 - 1 steps.
        const NOISE_PERIOD: u64 = 0x1ffff;
        let mut noise_steps = self.noise.advance(ticks);
        if noise_steps >= NOISE_PERIOD {
            noise_steps %= NOISE_PERIOD;
        }
        for _ in 0..noise_steps {
            let feedback = (self.noise_bits ^ (self.noise_bits >> 3)) & 1;
            self.noise_bits = (self.noise_bits >> 1) | (feedback << 16);
        }
        if !self.holding {
            let mut steps = self.envelope.advance(ticks);
            if self.shape & 9 == 8 {
                steps %= if self.shape & 2 != 0 { 64 } else { 32 };
            }
            for _ in 0..steps {
                self.step_envelope();
                if self.holding {
                    break;
                }
            }
        }
    }

    fn step_envelope(&mut self) {
        self.level += self.direction;
        if (0..=31).contains(&self.level) {
            return;
        }
        let alternate = self.shape & 2 != 0;
        if self.shape & 8 == 0 {
            self.level = 0;
            self.holding = true;
        } else if self.shape & 1 != 0 {
            self.level = if (self.shape & 4 != 0) ^ alternate {
                31
            } else {
                0
            };
            self.holding = true;
        } else if alternate {
            self.direction = -self.direction;
            self.level = self.level.clamp(0, 31);
        } else {
            self.level = if self.direction > 0 { 0 } else { 31 };
        }
    }

    pub(super) fn sample(&self) -> i32 {
        self.channels
            .iter()
            .enumerate()
            .map(|(index, channel)| {
                let tone = channel.high || self.mixer & (1 << index) != 0;
                let noise = self.noise_bits & 1 != 0 || self.mixer & (8 << index) != 0;
                if !tone || !noise {
                    0
                } else if channel.use_envelope {
                    ENVELOPE[self.level as usize]
                } else {
                    VOLUME[usize::from(channel.volume)]
                }
            })
            .sum()
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn libm_levels_match_the_cross_platform_digests() {
        let digest = |table: &[i32]| crate::table_digest(table.iter().map(|&value| value.into()));

        assert_eq!(digest(&*super::VOLUME), 0x5aa89699b6c5002d);
        assert_eq!(digest(&*super::ENVELOPE), 0xac40d53466846c9c);
    }
}
