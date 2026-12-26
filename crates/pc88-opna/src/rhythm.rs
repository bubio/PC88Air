//! Six externally supplied rhythm samples and their playback state.

use std::num::NonZeroU32;

use super::PCM_RATE_HZ;

#[derive(bincode::Encode, bincode::Decode, Clone, Copy, Debug, Eq, PartialEq)]
pub enum RhythmVoice {
    BassDrum,
    Snare,
    TopCymbal,
    HiHat,
    Tom,
    RimShot,
}

impl RhythmVoice {
    /// Hardware key-bit order and the order of the six rhythm assets.
    pub const ALL: [Self; 6] = [
        Self::BassDrum,
        Self::Snare,
        Self::TopCymbal,
        Self::HiHat,
        Self::Tom,
        Self::RimShot,
    ];
}

const FRACTION_BITS: u32 = 16;
/// Gain for each 0.75 dB attenuation step: `10^(-0.75 * steps / 20)`,
/// correctly rounded. Literals keep the table identical on every host, since
/// `powf` is off by one ulp at step 9 on macOS.
#[rustfmt::skip]
const GAIN: [f64; 64] = [
    1.0, 0.9172759353897796, 0.8413951416451951, 0.7717915155850124,
    0.7079457843841379, 0.6493816315762113, 0.5956621435290105, 0.5463865498818542,
    0.5011872336272722, 0.4597269885308722, 0.4216965034285822, 0.3868120546330522,
    0.35481338923357547, 0.3254617834980459, 0.29853826189179594, 0.27384196342643613,
    0.251188643150958, 0.2304092976055846, 0.21134890398366465, 0.19386526359522072,
    0.1778279410038923, 0.16311729092278385, 0.14962356560944334, 0.1372460961007562,
    0.12589254117941673, 0.11547819846894582, 0.10592537251772889, 0.09716279515771063,
    0.08912509381337455, 0.08175230379436502, 0.07498942093324558, 0.06878599123088075,
    0.06309573444801933, 0.05787619883491206, 0.053088444423098846, 0.04869675251658631,
    0.0446683592150963, 0.040973210981354154, 0.037583740428844416, 0.03447466065731494,
    0.03162277660168379, 0.02900681198693153, 0.0266072505979881, 0.0244061906804198,
    0.0223872113856834, 0.02053525026457146, 0.018836490894898, 0.017278259805078636,
    0.015848931924611134, 0.014537843856076621, 0.01333521432163324, 0.012232071190499313,
    0.011220184543019636, 0.010292005271944281, 0.009440608762859235, 0.008659643233600654,
    0.007943282347242814, 0.0072861817451322745, 0.006683439175686149, 0.0061305579214982085,
    0.005623413251903491, 0.0051582216507230555, 0.0047315125896148025, 0.00434010263644744,
];

#[derive(bincode::Encode, bincode::Decode, Debug)]
struct Sample {
    frames: Box<[[i16; 2]]>,
    step: u64,
}

#[derive(bincode::Encode, bincode::Decode, Debug, Default)]
struct Voice {
    sample: Option<Sample>,
    position: Option<u128>,
    level_pan: u8,
}

#[derive(bincode::Encode, bincode::Decode, Debug, Default)]
pub(super) struct Rhythm {
    voices: [Voice; 6],
    total_level: u8,
}

impl Rhythm {
    pub(super) fn set_sample(
        &mut self,
        voice: RhythmVoice,
        rate: NonZeroU32,
        frames: Box<[[i16; 2]]>,
    ) {
        let voice = &mut self.voices[voice as usize];
        voice.position = None;
        let step = (u64::from(rate.get()) << FRACTION_BITS) / PCM_RATE_HZ;
        voice.sample = (!frames.is_empty()).then_some(Sample { frames, step });
    }

    pub(super) fn write(&mut self, address: u8, value: u8) {
        match address {
            0x10 => {
                for (index, voice) in self.voices.iter_mut().enumerate() {
                    if value & (1 << index) != 0 {
                        voice.position = (value & 0x80 == 0 && voice.sample.is_some()).then_some(0);
                    }
                }
            }
            0x11 => self.total_level = value & 63,
            0x18..=0x1d => self.voices[usize::from(address - 0x18)].level_pan = value,
            _ => {}
        }
    }

    pub(super) fn advance(&mut self, frames: u128) {
        for voice in &mut self.voices {
            if let (Some(position), Some(sample)) = (voice.position, &voice.sample) {
                let next = position + frames * u128::from(sample.step);
                voice.position =
                    (next >> FRACTION_BITS < sample.frames.len() as u128).then_some(next);
            }
        }
    }

    pub(super) fn sample(&self) -> [i32; 2] {
        let mut mix = [0; 2];
        for voice in &self.voices {
            let (Some(position), Some(sample)) = (voice.position, &voice.sample) else {
                continue;
            };
            let instrument = GAIN[usize::from(31 - (voice.level_pan & 31))];
            let total = GAIN[usize::from(63 - self.total_level)];
            let gain = instrument * total * 0.7;
            let pcm = sample.frames[(position >> FRACTION_BITS) as usize];
            for (index, pan) in [0x80, 0x40].into_iter().enumerate() {
                if voice.level_pan & pan != 0 {
                    let scaled = f64::from(pcm[index]) * gain;
                    mix[index] += (scaled + 0.5_f64.copysign(scaled)) as i32;
                }
            }
        }
        mix
    }
}

#[cfg(test)]
mod tests {
    /// Each literal stays within one ulp of the host's `powf`.
    #[test]
    fn gain_literals_follow_the_formula() {
        for (steps, &gain) in super::GAIN.iter().enumerate() {
            let computed = 10.0_f64.powf(-0.75 * steps as f64 / 20.0);
            assert!(
                gain.to_bits().abs_diff(computed.to_bits()) <= 1,
                "step {steps}: {gain} vs {computed}"
            );
        }
    }
}
