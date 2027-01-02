//! Six four-operator FM channels clocked by the OPNA prescaler.

use super::{Bank, PCM_RATE_HZ, REFERENCE_HZ, SoundChip};
use std::f64::consts::FRAC_PI_2;
use std::sync::LazyLock;

const SLOT_ORDER: [usize; 4] = [0, 2, 1, 3];
const SPECIAL_ORDER: [usize; 3] = [2, 0, 1];
// Each mask names earlier operators that modulate the next operator.
const INPUTS: [[u8; 3]; 8] = [
    [1, 2, 4],
    [0, 3, 4],
    [0, 2, 5],
    [1, 0, 6],
    [1, 0, 4],
    [1, 1, 1],
    [1, 0, 0],
    [0, 0, 0],
];
const CARRIERS: [u8; 8] = [8, 8, 8, 8, 10, 14, 14, 15];

// Detune in mHz at 8 MHz, as recorded in X88000M.
const DETUNE: [[[i64; 3]; 4]; 8] = [
    [[0, 53, 106]; 4],
    [
        [53, 106, 106],
        [53, 106, 159],
        [53, 106, 159],
        [53, 106, 159],
    ],
    [
        [53, 106, 212],
        [53, 159, 212],
        [53, 159, 212],
        [53, 159, 264],
    ],
    [
        [106, 212, 264],
        [106, 212, 317],
        [106, 212, 317],
        [106, 264, 370],
    ],
    [
        [106, 264, 423],
        [159, 317, 423],
        [159, 317, 476],
        [159, 370, 529],
    ],
    [
        [212, 423, 582],
        [212, 423, 635],
        [212, 476, 688],
        [264, 529, 741],
    ],
    [
        [264, 582, 846],
        [317, 635, 899],
        [317, 688, 1005],
        [370, 741, 1058],
    ],
    [[423, 846, 1164]; 4],
];
const LFO_MILLIHZ: [u64; 8] = [3980, 5560, 6020, 6370, 6880, 9630, 48100, 72200];
const LFO_PM_CENTS: [f64; 8] = [0.0, 3.4, 6.7, 10.0, 14.0, 20.0, 40.0, 80.0];
const LFO_AM_DB: [f64; 4] = [0.0, 1.4, 5.9, 11.8];
const LFO_PITCH_SCALE: f64 = 0.7;
const LOG_PITCH_PER_CENT: f64 = std::f64::consts::LN_2 / 1200.0;
const ATTENUATION_PER_DB: f64 = 256.0 / 6.020_599_913_279_624;
const PHASE_RANGE: u64 = 1 << 32;
const REFERENCE_PHASE_RANGE: i64 = 1 << 24;
const PHASE_UNIT: u64 = PHASE_RANGE / REFERENCE_PHASE_RANGE as u64;
const REFERENCE_FM_RATE: u64 = 44_100;
const ENVELOPE_INCREMENTS: [u32; 64] = {
    let mut table = [0; 64];
    let mut rate = 2;
    while rate < 64 {
        table[rate as usize] = envelope_increment(rate);
        rate += 1;
    }
    table
};

static SINE_LOG: LazyLock<[i32; 256]> = LazyLock::new(|| {
    std::array::from_fn(|index| {
        let angle = (index as f64 + 0.5) * FRAC_PI_2 / 256.0;
        (-angle.sin().log2() * 256.0).round() as i32
    })
});
static AMPLITUDE: LazyLock<[i32; 256]> = LazyLock::new(|| {
    std::array::from_fn(|index| (8192.0 * 2.0_f64.powf(-(index as f64) / 256.0)).round() as i32)
});
static LFO_SINE: LazyLock<[i32; 1024]> = LazyLock::new(|| {
    std::array::from_fn(|index| {
        ((index as f64 * std::f64::consts::TAU / 1024.0).sin() * 1024.0) as i32
    })
});

/// The operator tables, looked up once per batch: each access to a `LazyLock`
/// costs 32-bit ARM a memory barrier.
#[derive(Clone, Copy)]
struct Tables {
    sine_log: &'static [i32; 256],
    amplitude: &'static [i32; 256],
}

impl Tables {
    fn get() -> Self {
        Self {
            sine_log: &SINE_LOG,
            amplitude: &AMPLITUDE,
        }
    }
}

#[derive(bincode::Encode, bincode::Decode, Clone, Copy, Debug, Default)]
struct Pitch {
    f_number: u16,
    block: u8,
}

impl Pitch {
    fn from_registers(high: u8, low: u8) -> Self {
        Self {
            f_number: u16::from_be_bytes([high & 7, low]),
            block: (high >> 3) & 7,
        }
    }

    fn note(self) -> u8 {
        let top = (self.f_number >> 7) as u8 & 15;
        if top < 8 {
            u8::from(top == 7)
        } else {
            2 + u8::from(top != 8)
        }
    }
}

#[derive(bincode::Encode, bincode::Decode, Clone, Copy, Debug, Default, Eq, PartialEq)]
enum Stage {
    Attack,
    Decay,
    Sustain,
    Release,
    Hold,
    #[default]
    Off,
}

const fn envelope_increment(rate: u32) -> u32 {
    let per_frame = if rate < 60 {
        (4 + rate % 4) << (3 + rate / 4)
    } else {
        32 << 16
    };
    let scale = match rate {
        0..32 => 210,
        32..44 => 200,
        _ => 167,
    };
    (per_frame * scale + 500) / 1000
}

#[derive(bincode::Encode, bincode::Decode, Debug)]
struct Operator {
    stage: Stage,
    level: i32,
    fraction: u32,
    phase: u32,
    step: u32,
    key_code: u8,
    manual_key: bool,
    inverted: bool,
    detune_multiple: u8,
    total_level: u8,
    attack: u8,
    decay: u8,
    sustain: u8,
    release: u8,
    shape: u8,
}

impl Default for Operator {
    fn default() -> Self {
        Self {
            stage: Stage::Off,
            level: 1023,
            fraction: 0,
            phase: 0,
            step: 0,
            key_code: 0,
            manual_key: false,
            inverted: false,
            detune_multiple: 0,
            total_level: 127,
            attack: 0,
            decay: 0,
            sustain: 0,
            release: 0,
            shape: 0,
        }
    }
}

impl Operator {
    fn tune(&mut self, pitch: Pitch, fm_period: u64) {
        let note = pitch.note();
        self.key_code = (pitch.block << 2) | note;
        let multiple = i64::from(self.detune_multiple & 15);
        let phase_scale = REFERENCE_HZ * (1 << 20) / (fm_period * 4 * REFERENCE_FM_RATE);
        let pitch_increment = (i64::from(pitch.f_number) << pitch.block) * phase_scale as i64;
        let pitch_increment = pitch_increment * (multiple * 2).max(1) / 2;
        let detune = usize::from((self.detune_multiple >> 4) & 3);
        let offset = if detune == 0 {
            0
        } else {
            let mhz = DETUNE[usize::from(pitch.block)][usize::from(note)][detune - 1];
            // Use the reference's nominal 8 MHz detune for both chips.
            2 * (mhz * REFERENCE_PHASE_RANGE * 32768 / (REFERENCE_FM_RATE as i64 * 1000))
        };
        let offset = if multiple == 0 {
            (offset + 1) / 2
        } else {
            offset * multiple
        };
        let sign = if self.detune_multiple & 0x40 == 0 {
            1
        } else {
            -1
        };
        let tuned = (pitch_increment + offset * sign) * 624 / 625;
        let output_step = ((tuned + (1 << 15)) >> 16).clamp(0, REFERENCE_PHASE_RANGE - 1) as u64;
        self.step = (output_step * PHASE_UNIT) as u32;
    }

    fn trigger(&mut self) {
        self.phase = 0;
        self.stage = Stage::Attack;
        self.fraction = 0;
        self.inverted = self.shape & 12 == 12;
    }

    fn key(&mut self, pressed: bool, csm_held: bool) -> bool {
        let rising = pressed && !self.manual_key;
        if rising {
            self.trigger();
        } else if !pressed && self.manual_key && !csm_held {
            self.release();
        }
        self.manual_key = pressed;
        rising
    }

    fn envelope_is_inverted(&self) -> bool {
        self.shape & 8 != 0 && self.inverted
    }

    fn active(&self) -> bool {
        // A latched inversion can restore output when SSG-EG is re-enabled.
        self.stage != Stage::Off || self.inverted
    }

    fn release(&mut self) {
        if self.envelope_is_inverted() {
            self.level = 1023 - self.level;
            self.inverted = false;
        }
        self.stage = Stage::Release;
    }

    fn envelope(&mut self) {
        let sustain = i32::from(self.release >> 4);
        let target = if sustain == 15 { 992 } else { sustain * 32 };
        if self.stage == Stage::Decay && self.level >= target {
            self.stage = Stage::Sustain;
            return;
        }
        let rate = match self.stage {
            Stage::Attack => self.attack & 31,
            Stage::Decay => self.decay & 31,
            Stage::Sustain => self.sustain & 31,
            Stage::Release => (self.release & 15) * 2 + 1,
            Stage::Hold | Stage::Off => return,
        };
        if rate == 0 {
            return;
        }
        let scaling = self.key_code >> (3 - (self.attack >> 6));
        let effective = u32::from((rate * 2 + scaling).min(63));
        if self.stage == Stage::Attack && effective >= 60 {
            self.level = 0;
            self.stage = Stage::Decay;
            self.fraction = 0;
            return;
        }
        // Keep fractional envelope steps in the FM clock domain.
        self.fraction += ENVELOPE_INCREMENTS[effective as usize];
        let mut steps = (self.fraction >> 16) as i32;
        self.fraction &= 0xffff;
        if steps == 0 {
            return;
        }
        match self.stage {
            Stage::Attack => {
                while steps > 0 && self.level > 0 {
                    self.level = (self.level - (self.level / 16 + 1)).max(0);
                    steps -= 1;
                }
                if self.level == 0 {
                    self.stage = Stage::Decay;
                    self.fraction = 0;
                }
            }
            Stage::Decay => {
                let applied = steps.min(target - self.level);
                self.level += applied;
                if self.level == target {
                    // Carry unused steps into the next envelope stage.
                    self.fraction += ((steps - applied) as u32) << 16;
                    self.stage = Stage::Sustain;
                }
            }
            Stage::Sustain | Stage::Release => {
                let applied = steps.min(1023 - self.level);
                self.level += applied;
                if self.level == 1023 {
                    self.fraction += ((steps - applied) as u32) << 16;
                    self.finish_envelope();
                }
            }
            Stage::Hold | Stage::Off => unreachable!(),
        }
    }

    fn finish_envelope(&mut self) {
        if self.stage == Stage::Release || self.shape & 8 == 0 {
            self.stage = Stage::Off;
        } else {
            self.inverted ^= self.shape & 2 != 0;
            if self.shape & 1 != 0 {
                self.stage = Stage::Hold;
            } else {
                self.level = 0;
                self.fraction = 0;
                self.stage = Stage::Decay;
            }
        }
    }

    fn sample(&mut self, modulation: i32, pm: f64, am: i32, tables: Tables) -> i32 {
        if !self.active() {
            return 0;
        }
        self.envelope();
        let step = if pm == 0.0 {
            self.step
        } else {
            let reference_step = self.step / PHASE_UNIT as u32;
            let delta = i64::from(round(f64::from(reference_step) * pm));
            let step = (i64::from(reference_step) + delta).clamp(0, REFERENCE_PHASE_RANGE - 1);
            (step as u64 * PHASE_UNIT) as u32
        };
        self.phase = self.phase.wrapping_add(step);
        let index = ((self.phase >> 22) as i32 + modulation) as usize & 1023;
        let quadrant = if index & 256 == 0 {
            index & 255
        } else {
            !index & 255
        };
        let level = if self.envelope_is_inverted() {
            1023 - self.level
        } else {
            self.level
        };
        let am = if self.decay & 128 != 0 { am } else { 0 };
        let log = tables.sine_log[quadrant] + level * 4 + i32::from(self.total_level) * 32 + am;
        let amplitude = if log >= (13 << 8) {
            0
        } else {
            tables.amplitude[log as usize & 255] >> (log >> 8)
        };
        if index & 512 == 0 {
            amplitude
        } else {
            -amplitude
        }
    }
}

#[derive(bincode::Encode, bincode::Decode, Debug)]
struct Channel {
    operators: [Operator; 4],
    pitch: Pitch,
    pitch_high: u8,
    special_pitch: [Pitch; 3],
    special_high: [u8; 3],
    algorithm: u8,
    stereo: u8,
    feedback: [i32; 2],
    previous_op2: i32,
}

impl Default for Channel {
    fn default() -> Self {
        Self {
            operators: std::array::from_fn(|_| Operator::default()),
            pitch: Pitch::default(),
            pitch_high: 0,
            special_pitch: [Pitch::default(); 3],
            special_high: [0; 3],
            algorithm: 0,
            stereo: 0xc0,
            feedback: [0; 2],
            previous_op2: 0,
        }
    }
}

impl Channel {
    fn retune(&mut self, special: bool, fm_period: u64) {
        for (index, operator) in self.operators.iter_mut().enumerate() {
            let pitch = if special && index < 3 {
                self.special_pitch[index]
            } else {
                self.pitch
            };
            operator.tune(pitch, fm_period);
        }
    }

    fn sample(&mut self, lfo: (i32, i32), tables: Tables) -> i32 {
        let algorithm = usize::from(self.algorithm & 7);
        let (pm, am) = if lfo == (0, 0) {
            (0.0, 0)
        } else {
            let pm =
                LFO_PM_CENTS[usize::from(self.stereo & 7)] * LFO_PITCH_SCALE * f64::from(lfo.0)
                    / 1024.0
                    * LOG_PITCH_PER_CENT;
            let am = LFO_AM_DB[usize::from((self.stereo >> 4) & 3)] * f64::from(lfo.1) / 1024.0
                * ATTENUATION_PER_DB;
            (pm, round(am))
        };
        let feedback = (self.algorithm >> 3) & 7;
        let input = if feedback == 0 {
            0
        } else {
            (self.feedback[0] + self.feedback[1]) >> (10 - feedback)
        };
        // OP1 routes its previous sample. OP3 also reads OP2's previous sample.
        let previous_op1 = self.feedback[0];
        self.feedback = [
            self.operators[0].sample(input, pm, am, tables),
            previous_op1,
        ];
        let mut output = [previous_op1, 0, 0, 0];
        for index in 1..4 {
            let mask = INPUTS[algorithm][index - 1];
            let routed = if index == 2 {
                mix_mask(&[previous_op1, self.previous_op2], mask)
            } else {
                mix_mask(&output[..index], mask)
            };
            let input = routed >> 1;
            output[index] = self.operators[index].sample(input, pm, am, tables);
        }
        self.previous_op2 = output[1];
        mix_mask(&output, CARRIERS[algorithm])
    }

    fn active(&self) -> bool {
        self.feedback[0] != 0 || self.operators.iter().any(Operator::active)
    }
}

/// Rounds half away from zero like `f64::round`, which some hosts lack an
/// instruction for. The value must fit in `i32`.
fn round(value: f64) -> i32 {
    let whole = value as i32;
    let fraction = value - f64::from(whole);
    whole + i32::from(fraction >= 0.5) - i32::from(fraction <= -0.5)
}

fn mix_mask(samples: &[i32], mask: u8) -> i32 {
    samples
        .iter()
        .enumerate()
        .filter(|(bit, _)| mask & (1 << bit) != 0)
        .map(|(_, value)| value)
        .sum()
}

#[derive(bincode::Encode, bincode::Decode, Debug, Default)]
pub(super) struct Fm {
    channels: [Channel; 6],
    six_channels: bool,
    special_mode: bool,
    csm_remaining: u64,
    csm_attack_pending: bool,
    lfo_step: u32,
    lfo_phase: u32,
    clock_remainder: u64,
    output_history: [[i32; 2]; 3],
}

impl Fm {
    pub(super) fn write(&mut self, bank: Bank, address: u8, value: u8, period: u64) {
        if bank == Bank::Main {
            match address {
                0x22 => {
                    if value & 8 == 0 {
                        self.lfo_phase = 0;
                        self.lfo_step = 0;
                    } else {
                        let rate = REFERENCE_FM_RATE * 1000;
                        let scaled =
                            LFO_MILLIHZ[usize::from(value & 7)] * REFERENCE_PHASE_RANGE as u64;
                        self.lfo_step = ((scaled + rate / 2) / rate * PHASE_UNIT) as u32;
                    }
                    return;
                }
                0x27 => {
                    if value & 0x80 == 0 {
                        self.advance_csm_gate(self.csm_remaining);
                    }
                    self.special_mode = value & 0xc0 != 0;
                    self.retune(period);
                    return;
                }
                0x28 => {
                    let local = usize::from(value & 3);
                    let upper_bank = value & 4 != 0;
                    if local != 3 && (!upper_bank || self.six_channels) {
                        let csm_held = local == 2
                            && !upper_bank
                            && (self.csm_remaining != 0 || self.csm_attack_pending);
                        let channel = &mut self.channels[local + 3 * usize::from(upper_bank)];
                        for (slot, operator) in channel.operators.iter_mut().enumerate() {
                            let rising = operator.key(value & (16 << slot) != 0, csm_held);
                            if rising && slot == 0 {
                                channel.feedback = [0; 2];
                            }
                            if rising && slot == 1 {
                                channel.previous_op2 = 0;
                            }
                        }
                    }
                    return;
                }
                0x29 => {
                    self.six_channels = value & 0x80 != 0;
                    return;
                }
                _ => {}
            }
        }
        let local = usize::from(address & 3);
        if local == 3 {
            return;
        }
        let base = 3 * bank as usize;
        let channel = &mut self.channels[base + local];
        let special = self.special_mode && bank == Bank::Main && local == 2;
        match address {
            0x30..=0x9f => {
                let slot = SLOT_ORDER[usize::from((address >> 2) & 3)];
                let operator = &mut channel.operators[slot];
                match address >> 4 {
                    3 => {
                        operator.detune_multiple = value & 0x7f;
                        let pitch = if special && slot < 3 {
                            channel.special_pitch[slot]
                        } else {
                            channel.pitch
                        };
                        operator.tune(pitch, period);
                    }
                    4 => operator.total_level = value & 0x7f,
                    5 => operator.attack = value & 0xdf,
                    6 => operator.decay = value & 0x9f,
                    7 => operator.sustain = value & 31,
                    8 => operator.release = value,
                    _ => operator.shape = value & 15,
                }
            }
            0xa0..=0xa2 => {
                channel.pitch = Pitch::from_registers(channel.pitch_high, value);
                channel.retune(special, period);
            }
            0xa4..=0xa6 => channel.pitch_high = value,
            0xa8..=0xaa if bank == Bank::Main => {
                let channel = &mut self.channels[2];
                let slot = SPECIAL_ORDER[local];
                channel.special_pitch[slot] =
                    Pitch::from_registers(channel.special_high[slot], value);
                channel.retune(self.special_mode, period);
            }
            0xac..=0xae if bank == Bank::Main => {
                self.channels[2].special_high[SPECIAL_ORDER[local]] = value;
            }
            0xb0..=0xb2 => channel.algorithm = value & 0x3f,
            0xb4..=0xb6 => channel.stereo = value & 0xf7,
            _ => {}
        }
    }

    pub(super) fn retune(&mut self, period: u64) {
        for (index, channel) in self.channels.iter_mut().enumerate() {
            channel.retune(self.special_mode && index == 2, period);
        }
    }

    pub(super) fn csm_deadline(&self) -> Option<u64> {
        (self.csm_remaining != 0).then_some(self.csm_remaining)
    }

    pub(super) fn advance_csm_gate(&mut self, cycles: u64) {
        let previous = self.csm_remaining;
        self.csm_remaining = previous.saturating_sub(cycles);
        if previous != 0 && self.csm_remaining == 0 && !self.csm_attack_pending {
            self.csm_release();
        }
    }

    pub(super) fn csm_trigger(&mut self, pulse: u64) {
        self.csm_remaining = pulse;
        self.csm_attack_pending = true;
        let channel = &mut self.channels[2];
        channel.feedback = [0; 2];
        channel.previous_op2 = 0;
        for operator in &mut channel.operators {
            operator.trigger();
        }
    }

    fn csm_release(&mut self) {
        for operator in &mut self.channels[2].operators {
            if !operator.manual_key {
                operator.release();
            }
        }
    }

    pub(super) fn advance(&mut self, cycles: u64) {
        let steps = self.advance_clock(cycles);
        if steps == 0 {
            return;
        }
        let lfo_step = self.lfo_step;
        if !self.channels.iter().any(Channel::active) {
            for _ in 0..steps.min(3) {
                self.record_output([0; 2]);
            }
            self.lfo_phase = self
                .lfo_phase
                .wrapping_add(lfo_step.wrapping_mul(steps as u32));
            return;
        }
        let tables = Tables::get();
        for _ in 0..steps {
            self.lfo_phase = self.lfo_phase.wrapping_add(lfo_step);
            let lfo = if lfo_step == 0 {
                (0, 0)
            } else {
                let phase = (self.lfo_phase >> 22) as usize;
                (LFO_SINE[phase], (1024 - LFO_SINE[(phase + 256) & 1023]) / 2)
            };
            let mut output = [0; 2];
            for (index, channel) in self.channels.iter_mut().enumerate() {
                if !channel.active() {
                    continue;
                }
                let sample = channel.sample(lfo, tables);
                if index >= 3 && !self.six_channels {
                    continue;
                }
                if channel.stereo & 0x80 != 0 {
                    output[0] += sample;
                }
                if channel.stereo & 0x40 != 0 {
                    output[1] += sample;
                }
            }
            self.record_output(output);
            // A short pulse must be heard by at least one synthesis step.
            if std::mem::take(&mut self.csm_attack_pending) && self.csm_remaining == 0 {
                self.csm_release();
            }
        }
    }

    /// Converts reference cycles to FM steps.
    fn advance_clock(&mut self, cycles: u64) -> u64 {
        let total =
            u128::from(cycles) * u128::from(REFERENCE_FM_RATE) + u128::from(self.clock_remainder);
        // Most advances are short, and 32-bit hosts divide wider values slowly.
        if let Ok(total) = u32::try_from(total) {
            self.clock_remainder = u64::from(total % REFERENCE_HZ as u32);
            return u64::from(total / REFERENCE_HZ as u32);
        }
        self.clock_remainder = (total % u128::from(REFERENCE_HZ)) as u64;
        (total / u128::from(REFERENCE_HZ)) as u64
    }

    fn record_output(&mut self, output: [i32; 2]) {
        self.output_history = [output, self.output_history[0], self.output_history[1]];
    }

    pub(super) fn sample(&self, chip: SoundChip, pcm_remainder: u64) -> [i32; 2] {
        // Both remainders are below REFERENCE_HZ. The rates share a factor of
        // 100, without which the products fit in 32 bits.
        const {
            assert!(PCM_RATE_HZ.is_multiple_of(100) && REFERENCE_FM_RATE.is_multiple_of(100));
            assert!(REFERENCE_HZ * (PCM_RATE_HZ / 100) <= i32::MAX as u64);
        }
        let pcm_rate = PCM_RATE_HZ as i32;
        let phase = (self.clock_remainder as i32 * (pcm_rate / 100)
            - pcm_remainder as i32 * (REFERENCE_FM_RATE / 100) as i32)
            / (REFERENCE_HZ / 100) as i32;
        // The most recent FM step can follow PCM within the same guest cycle.
        let newest = usize::from(phase < 0);
        let weight = phase.rem_euclid(pcm_rate);
        let gain = |sample: i32| {
            let half = sample >> 1;
            match chip {
                SoundChip::Ym2203 => half * 2,
                SoundChip::Ym2608 => (half * 8 + half.signum() * 2) / 5,
            }
        };
        std::array::from_fn(|side| {
            let previous = gain(self.output_history[newest + 1][side]);
            let latest = gain(self.output_history[newest][side]);
            let scaled = i64::from(latest - previous) * i64::from(weight);
            // Quiet differences avoid the slow 64-bit division of 32-bit hosts.
            previous
                + i32::try_from(scaled).map_or_else(
                    |_| (scaled / i64::from(pcm_rate)) as i32,
                    |scaled| scaled / pcm_rate,
                )
        })
    }
}

#[cfg(test)]
mod tests {
    use super::envelope_increment;

    #[test]
    fn rounding_matches_f64_round() {
        let near = [0.5, 1.5, 2.5, 0.499_999_999_999_999_94, 8_388_607.5];
        let spread = (0..4_000).map(|index| f64::from(index) * 0.123_456_7);
        for value in near.into_iter().chain(spread) {
            for value in [value, -value] {
                assert_eq!(f64::from(super::round(value)), value.round(), "{value}");
            }
        }
    }

    #[test]
    fn the_highest_envelope_rates_share_a_plateau() {
        assert!(envelope_increment(59) < envelope_increment(60));
        assert!((61..=63).all(|rate| envelope_increment(rate) == envelope_increment(60)));
    }

    #[test]
    fn libm_tables_match_the_cross_platform_digests() {
        let digest = |table: &[i32]| crate::table_digest(table.iter().map(|&value| value.into()));

        assert_eq!(digest(&*super::SINE_LOG), 0x85297fa426855b9b);
        assert_eq!(digest(&*super::AMPLITUDE), 0x66a84da56036b11a);
        assert_eq!(digest(&*super::LFO_SINE), 0x30ce5dd8979efc1f);
    }
}
