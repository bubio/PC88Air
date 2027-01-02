//! PCM of generated register programs, compared with X88000M's.
//!
//! The digests come from X88000M 1.0.12's `CPC88Opna`, given the same writes at the same
//! 4 MHz clocks. Change one only for an intended difference from X88000M.

use pc88_opna::{Bank, Opna, SoundChip};
use pc88_time::ClockRatio;
use std::num::NonZeroU64;

#[derive(Clone, Copy, Debug)]
pub enum Event {
    Write(Bank, u8, u8),
    /// Selects a prescaler, which has no data.
    Select(u8),
    Advance(u64),
}

use Event::{Advance, Select, Write};

/// xorshift64*, so every program is reproducible from its seed.
struct Random(u64);

impl Random {
    fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1)
    }

    fn below(&mut self, bound: u64) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        (self.0.wrapping_mul(0x2545_f491_4f6c_dd1d) >> 32) % bound
    }

    fn byte(&mut self) -> u8 {
        self.below(256) as u8
    }

    fn one_in(&mut self, count: u64) -> bool {
        self.below(count) == 0
    }
}

/// The value of an operator or channel register, mostly one that is heard.
fn fm_value(random: &mut Random, register: u8) -> u8 {
    let any = random.byte();
    match register {
        0x40 => any % 64,
        0x50 if !random.one_in(8) => any | 0x10,
        0x90 if !random.one_in(4) => 0,
        0xb4 => any | [0xc0, 0x80, 0x40][random.below(3) as usize],
        _ => any,
    }
}

pub fn fm_program(seed: u64, chip: SoundChip) -> Vec<Event> {
    let random = &mut Random::new(seed);
    let opna = chip == SoundChip::Ym2608;
    let banks: &[Bank] = if opna {
        &[Bank::Main, Bank::Extended]
    } else {
        &[Bank::Main]
    };
    let mut events = vec![Write(Bank::Main, 0x29, 0x80)];
    for &bank in banks {
        for channel in 0..3 {
            for register in [0x30, 0x40, 0x50, 0x60, 0x70, 0x80, 0x90] {
                for slot in 0..4 {
                    let value = fm_value(random, register);
                    events.push(Write(bank, register + slot * 4 + channel, value));
                }
            }
            for register in [0xa4, 0xa0, 0xb0, 0xb4] {
                let value = fm_value(random, register);
                events.push(Write(bank, register + channel, value));
            }
        }
    }
    for _ in 0..60 {
        let bank = banks[random.below(banks.len() as u64) as usize];
        let channel = random.below(3) as u8;
        let mut write = |bank, register, value| events.push(Write(bank, register, value));
        match random.below(20) {
            0..=7 => {
                let upper = if bank == Bank::Main { 0 } else { 4 };
                let slots = if random.one_in(3) {
                    0
                } else {
                    random.byte() & 0xf0
                };
                write(Bank::Main, 0x28, slots | upper | channel);
            }
            8..=10 => {
                let register = 0x30 + 0x10 * random.below(7) as u8;
                let slot = random.below(4) as u8;
                let value = fm_value(random, register);
                write(bank, register + slot * 4 + channel, value);
            }
            11 | 12 => {
                write(bank, 0xa4 + channel, random.byte());
                write(bank, 0xa0 + channel, random.byte());
            }
            13 => {
                write(bank, 0xac + channel, random.byte());
                write(bank, 0xa8 + channel, random.byte());
            }
            14 => write(bank, 0xb0 + channel, random.byte()),
            15 => {
                let value = fm_value(random, 0xb4);
                write(bank, 0xb4 + channel, value);
            }
            16 => write(Bank::Main, 0x22, random.byte() & 15),
            17 => write(Bank::Main, 0x27, random.byte()),
            18 => {
                if random.one_in(2) {
                    write(Bank::Main, 0x27, 0);
                }
                write(Bank::Main, 0x24, 0xe0 | random.byte());
                write(Bank::Main, 0x25, random.byte());
                write(Bank::Main, 0x26, random.byte());
                write(Bank::Main, 0x27, random.byte());
            }
            _ if random.one_in(2) => events.push(Select(0x2d + random.below(3) as u8)),
            _ if random.one_in(4) => write(Bank::Main, 0x29, random.byte()),
            _ => write(Bank::Main, 0x29, 0x80),
        }
        events.push(Advance(1 + random.below(4_000)));
    }
    events
}

/// Writes channel 3 only: Timer A keys it through CSM while `$28` also keys
/// it on and off close to the pulses, with and without own pitches.
pub fn csm_program(seed: u64) -> Vec<Event> {
    let random = &mut Random::new(seed);
    let mut events = Vec::new();
    let write = |events: &mut Vec<_>, register, value| {
        events.push(Write(Bank::Main, register, value));
    };
    for slot in 0..4 {
        for (register, value) in [
            (0x32, 1 + random.byte() % 8),
            (0x42, random.byte() % 32),
            (0x52, 0x14 | random.byte()),
            (0x62, random.byte() & 31),
            (0x72, random.byte() & 31),
            (0x82, random.byte()),
        ] {
            write(&mut events, register + slot * 4, value);
        }
    }
    for (register, value) in [(0xa6, 0x22), (0xa2, 0), (0xb2, random.byte()), (0xb6, 0xc0)] {
        write(&mut events, register, value);
    }
    for _ in 0..150 {
        match random.below(12) {
            0..=4 => {
                let slots = if random.one_in(2) {
                    0
                } else {
                    random.byte() & 0xf0
                };
                write(&mut events, 0x28, slots | 2);
            }
            5 | 6 => {
                if random.one_in(2) {
                    write(&mut events, 0x27, 0);
                }
                write(&mut events, 0x24, 0xfc | random.byte());
                write(&mut events, 0x25, random.byte());
                write(&mut events, 0x27, 0x81);
            }
            7 => write(&mut events, 0x27, random.byte()),
            8 => {
                let slot = random.below(4) as u8;
                let shape = [0, 0x0c, 0x0e][random.below(3) as usize];
                write(&mut events, 0x92 + slot * 4, shape);
            }
            9 => write(&mut events, 0xac + random.below(3) as u8, random.byte()),
            10 => {
                // The latch belongs to the lower bank alone.
                let register = 0xac + random.below(3) as u8;
                events.push(Write(Bank::Extended, register, random.byte()));
            }
            _ => write(&mut events, 0xa8 + random.below(3) as u8, random.byte()),
        }
        events.push(Advance(1 + random.below(400)));
    }
    events
}

/// Fast SSG-type envelopes, which repeat many times under one key.
pub fn fm_ssg_program(seed: u64) -> Vec<Event> {
    let random = &mut Random::new(seed);
    let mut events = Vec::new();
    for channel in 0..3 {
        for slot in 0..4 {
            for (register, value) in [
                (0x30, 1),
                (0x40, 0),
                (0x50, 31),
                (0x60, 20 + random.byte() % 12),
                (0x70, 20 + random.byte() % 12),
                (0x80, random.byte()),
                (0x90, 8 | random.byte()),
            ] {
                events.push(Write(Bank::Main, register + slot * 4 + channel, value));
            }
        }
        for (register, value) in [(0xa4, 0x32), (0xa0, random.byte()), (0xb0, 7)] {
            events.push(Write(Bank::Main, register + channel, value));
        }
    }
    for _ in 0..12 {
        let channel = random.below(3) as u8;
        let slots = if random.one_in(4) { 0 } else { 0xf0 };
        events.push(Write(Bank::Main, 0x28, slots | channel));
        events.push(Advance(1 + random.below(20_000)));
    }
    events
}

/// Six channels loud enough to clip.
pub fn loud_program(seed: u64) -> Vec<Event> {
    let random = &mut Random::new(seed);
    let mut events = vec![Write(Bank::Main, 0x29, 0x80)];
    for (bank, upper) in [(Bank::Main, 0), (Bank::Extended, 4)] {
        for channel in 0..3 {
            for slot in 0..4 {
                for (register, value) in [(0x30, 8 | random.byte()), (0x40, 0), (0x50, 31)] {
                    events.push(Write(bank, register + slot * 4 + channel, value));
                }
            }
            for (register, value) in [(0xa4, 0x3a), (0xa0, random.byte()), (0xb0, 7), (0xb4, 0xc0)]
            {
                events.push(Write(bank, register + channel, value));
            }
            events.push(Write(Bank::Main, 0x28, 0xf0 | upper | channel));
        }
    }
    events.push(Advance(80_000));
    events
}

pub fn ssg_program(seed: u64) -> Vec<Event> {
    let random = &mut Random::new(seed);
    let mut events = Vec::new();
    for _ in 0..80 {
        let mut write = |register, value| events.push(Write(Bank::Main, register, value));
        match random.below(14) {
            0..=3 => {
                let register = random.below(6) as u8;
                let small = register & 1 != 0 && !random.one_in(6);
                write(register, if small { 0 } else { random.byte() });
            }
            4 => write(6, random.byte()),
            5 | 6 => write(7, random.byte()),
            7..=9 => write(8 + random.below(3) as u8, random.byte()),
            10 => write(11, random.byte()),
            11 => write(12, if random.one_in(6) { random.byte() } else { 0 }),
            12 => write(13, random.byte()),
            _ => events.push(Select(0x2d + random.below(3) as u8)),
        }
        events.push(Advance(1 + random.below(6_000)));
    }
    events
}

/// Plays the DRAM, as x1 or x8, and bytes from the CPU.
pub fn adpcm_program(seed: u64) -> Vec<Event> {
    let random = &mut Random::new(seed);
    let mut events = Vec::new();
    let write = |events: &mut Vec<_>, register, value| {
        events.push(Write(Bank::Extended, register, value));
    };
    let start = random.below(0x2000) as u16;
    let address = |events: &mut Vec<_>, register: u8, block: u16| {
        let [low, high] = block.to_le_bytes();
        events.push(Write(Bank::Extended, register, low));
        events.push(Write(Bank::Extended, register + 1, high));
    };
    write(&mut events, 0x10, 0x00);
    write(&mut events, 0x00, 0x60);
    let width = if random.one_in(2) { 0 } else { 2 };
    write(&mut events, 0x01, 0xc0 | width);
    address(&mut events, 0x02, start);
    address(&mut events, 0x04, start.wrapping_add(7));
    address(&mut events, 0x0c, 0xffff);
    for _ in 0..256 {
        write(&mut events, 0x08, random.byte());
    }
    write(&mut events, 0x00, 0x00);
    write(&mut events, 0x0b, 0xff);
    for _ in 0..40 {
        match random.below(16) {
            0..=3 => {
                write(&mut events, 0x00, 0x01);
                write(&mut events, 0x00, 0x00);
                let first = start.wrapping_add(random.below(6) as u16);
                address(&mut events, 0x02, first);
                address(
                    &mut events,
                    0x04,
                    first.wrapping_add(random.below(3) as u16),
                );
                if random.one_in(2) {
                    write(&mut events, 0x10, 0x80);
                }
                let repeat = if random.one_in(2) { 0x10 } else { 0 };
                write(&mut events, 0x00, 0xa0 | repeat);
            }
            4 => address(
                &mut events,
                0x0c,
                start.wrapping_add(random.below(8) as u16),
            ),
            5 => address(&mut events, 0x0c, 0xffff),
            6..=8 => address(&mut events, 0x09, random.below(0x10000) as u16),
            9 | 10 => write(&mut events, 0x0b, random.byte()),
            11 => write(&mut events, 0x01, width | (random.byte() & 0xc0)),
            12 => write(&mut events, 0x00, 0x00),
            13 => {
                write(&mut events, 0x00, 0x00);
                if random.one_in(2) {
                    write(&mut events, 0x10, 0x80);
                }
                write(&mut events, 0x00, 0x80);
                for _ in 0..12 {
                    write(&mut events, 0x08, random.byte());
                    events.push(Advance(1 + random.below(1_500)));
                }
            }
            14 => write(&mut events, 0x08, random.byte()),
            _ => write(&mut events, 0x10, random.byte()),
        }
        events.push(Advance(1 + random.below(6_000)));
    }
    events
}

/// Calls `output` with each sample, and with both status registers after each
/// advance.
pub fn play(chip: SoundChip, events: &[Event], mut output: impl FnMut([i16; 2])) {
    let mut opna = Opna::with_chip(ClockRatio::new(1, NonZeroU64::MIN), chip);
    for &event in events {
        match event {
            Write(bank, address, value) => {
                opna.select_address(bank, address);
                opna.write_data(bank, value);
            }
            Select(address) => opna.select_address(Bank::Main, address),
            Advance(ticks) => {
                opna.advance_ticks_with_audio(ticks, |s| output([s.left, s.right]))
                    .unwrap();
                output([Bank::Main, Bank::Extended].map(|bank| opna.read_status(bank).into()));
            }
        }
    }
}

/// FNV-1a over the little-endian output of `play`.
fn digest(chip: SoundChip, events: &[Event]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    play(chip, events, |frame| {
        for byte in frame.into_iter().flat_map(i16::to_le_bytes) {
            hash = (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3);
        }
    });
    hash
}

fn check(chip: SoundChip, expected: &[u64], program: impl Fn(u64) -> Vec<Event>) {
    let differing: Vec<_> = (1..)
        .zip(expected)
        .filter(|&(seed, &expected)| digest(chip, &program(seed)) != expected)
        .map(|(seed, _)| seed)
        .collect();
    assert!(differing.is_empty(), "{chip:?} seeds {differing:?}");
}

#[test]
fn ym2203_fm_programs_match_x88000m() {
    let chip = SoundChip::Ym2203;
    check(chip, &OPN_FM, |seed| fm_program(seed, chip));
}

#[test]
fn ym2608_fm_programs_match_x88000m() {
    let chip = SoundChip::Ym2608;
    check(chip, &OPNA_FM, |seed| fm_program(seed, chip));
}

#[test]
fn csm_programs_match_x88000m() {
    check(SoundChip::Ym2203, &OPN_CSM, csm_program);
    check(SoundChip::Ym2608, &OPNA_CSM, csm_program);
}

#[test]
fn repeating_fm_ssg_envelopes_match_x88000m() {
    check(SoundChip::Ym2608, &FM_SSG, fm_ssg_program);
}

/// The only pitch whose step tells how a halved detune is rounded.
#[test]
fn a_halved_detune_matches_x88000m() {
    let mut events = vec![Select(0x2f)];
    for slot in 0..4 {
        let level = if slot == 3 { 0 } else { 127 };
        for (register, value) in [
            (0x30, 0x30),
            (0x40, level),
            (0x50, 31),
            (0x60, 0),
            (0x70, 0),
            (0x80, 15),
        ] {
            events.push(Write(Bank::Main, register + slot * 4, value));
        }
    }
    for (register, value) in [(0xa4, 0x35), (0xa0, 0x96), (0xb0, 7), (0x28, 0xf0)] {
        events.push(Write(Bank::Main, register, value));
    }
    events.push(Advance(400_000));
    check(SoundChip::Ym2203, &[0x0b22_d4de_55ce_3fca], |_| {
        events.clone()
    });
}

#[test]
fn clipping_fm_channels_match_x88000m() {
    check(SoundChip::Ym2608, &LOUD, loud_program);
}

#[test]
fn ssg_programs_match_x88000m() {
    check(SoundChip::Ym2203, &OPN_SSG, ssg_program);
    check(SoundChip::Ym2608, &OPNA_SSG, ssg_program);
}

#[test]
fn adpcm_programs_match_x88000m() {
    check(SoundChip::Ym2608, &ADPCM, adpcm_program);
}

const OPN_FM: [u64; 24] = [
    0x3fec_bacb_be56_5e64,
    0x85f5_308a_ad65_de30,
    0x5b48_156b_f7f6_f4b4,
    0xb934_fb9b_2af7_7484,
    0x3e90_7424_543b_a3dd,
    0xf0a0_a0f3_0cbc_f8f5,
    0x2964_57de_0172_ad11,
    0x1dd4_2411_13de_6c21,
    0x49d2_d774_e63b_1ccd,
    0xe03d_a29d_55e3_e321,
    0xc5d8_cd2f_8f41_f214,
    0x8fdf_fe17_fb90_c8d0,
    0x3016_58f3_bdee_0e8c,
    0x5788_7447_5c0c_fbf4,
    0x4fb4_7d56_db34_a918,
    0xe8ae_b10b_9419_3095,
    0x161e_9703_e2e3_6d11,
    0xa4a3_df14_ab42_0956,
    0x2c47_4cb9_e5f9_9490,
    0x234b_249a_52a1_f031,
    0x13ae_a338_b1fa_3855,
    0xfca4_e0a0_0b16_8c63,
    0x6ee8_3a1a_91d8_4129,
    0x068a_e82a_491f_b831,
];
const OPNA_FM: [u64; 48] = [
    0xe353_e99c_444e_7402,
    0x6c0b_3b7c_bcc3_2d46,
    0x6102_dade_e36e_92bc,
    0x2240_6afb_2ec9_f7bf,
    0x8a88_5ecf_5db6_04e8,
    0xb5ed_4b80_2cd5_f4e2,
    0x397c_dbf1_fd10_8228,
    0x2783_f8a6_3bdd_cc59,
    0xe8b5_e9a0_c64d_c6fa,
    0x5a7a_a824_cb12_cf5d,
    0xc35d_d375_0f27_867b,
    0xcb0c_352e_2912_389b,
    0x3483_f15c_850d_57ea,
    0xee6d_2c51_cb5e_9fcd,
    0x799b_76ca_e6ac_9989,
    0xa28a_4336_d653_7984,
    0x0ffd_99aa_02ef_e856,
    0xd30c_b2df_596a_6820,
    0xf486_91d9_9d35_b9a2,
    0x471f_7f74_e206_957e,
    0xf37b_0801_8fe0_73ce,
    0x814e_3a73_8fb6_db59,
    0x85ac_3457_312e_3d02,
    0x61d6_b29f_c2c2_a06f,
    0x7248_7232_c4a4_5866,
    0x4c16_7c9a_d780_8c89,
    0xe786_59bf_0006_a022,
    0xb654_83d6_57c6_ff66,
    0x886d_0bfc_3201_c936,
    0x0871_6f5d_d395_fc04,
    0xf346_cc3f_063e_b494,
    0xbc6a_42b2_317a_8f21,
    0x2aef_b5cf_a364_f74b,
    0xe76f_4231_d57e_4e49,
    0x7a2f_1f5c_f696_5530,
    0x9900_275d_ba53_2ef1,
    0x1da8_3757_e8fe_3d76,
    0xb2be_deb9_cb1d_8242,
    0x44c6_3e27_09fa_cc82,
    0xff14_bd1a_02fa_45d0,
    0xa224_3cfd_c5aa_2b37,
    0x352d_222f_e9b9_f735,
    0x55cc_6b5c_3f3b_aa08,
    0x4f9f_bd27_7324_459c,
    0xe599_0e17_301a_bd95,
    0x16b4_24d2_dd48_c5dd,
    0xb760_6584_db8b_9aed,
    0xc4c1_50e4_d79f_473f,
];
const OPN_SSG: [u64; 16] = [
    0x83f1_5e13_47aa_df11,
    0x5080_2bee_c038_25fd,
    0x615d_5463_48ec_40ed,
    0xc714_5c94_9425_2115,
    0xb322_1f34_5f79_7dc1,
    0xe1d4_f981_2558_692d,
    0x6c55_e9f6_1598_fbad,
    0x31a3_9fb2_86e8_212d,
    0x03fe_c2f4_f9df_6701,
    0x8c3e_0530_4a9c_5965,
    0x9b3c_8711_685b_3ded,
    0x4502_2264_3ebe_4bdd,
    0x5b12_3e07_c5b8_f841,
    0x2869_3df0_9829_abf9,
    0xb847_9588_836a_2851,
    0x2c41_cd35_fd15_244d,
];
const OPNA_SSG: [u64; 32] = [
    0xee1d_738a_7788_da39,
    0x985c_7345_d134_f115,
    0xe5e6_f01d_7c1f_185d,
    0x6a00_ed1b_e03b_2f55,
    0xbfc6_6b44_73db_1d79,
    0x77c5_d2bf_e83f_28d5,
    0xbf1b_166a_73c5_e89d,
    0x37ea_981e_2b40_ec4d,
    0xa70c_5a2f_35c3_5f01,
    0x5129_9156_9722_8301,
    0x4522_f41c_31d4_3821,
    0x6d51_ba7f_8834_3f05,
    0xf3c4_ee0a_a096_4be1,
    0x8f69_225e_e72d_062d,
    0xb506_75dd_3325_cc41,
    0xe80f_d64d_8e1b_af75,
    0x602f_2436_0b81_45e9,
    0xb9b3_e737_99c4_1a31,
    0x561a_d5af_4f1b_a46d,
    0x4606_3eb5_ba74_01d5,
    0x7375_bdd8_34fa_1a99,
    0x4aa8_d48f_4111_3f91,
    0xfeb0_f007_f63f_19d9,
    0x4ce7_084f_782b_4b49,
    0x76bc_761a_cf42_34b1,
    0xb9ca_0b07_422a_a2bd,
    0xc23e_72c1_3d3f_3609,
    0xbb5d_6400_cb78_5291,
    0xeb9a_33f1_6296_ba19,
    0x7a7c_90f7_cc65_cea1,
    0xb218_62a6_3889_47d9,
    0xc261_6c31_01f6_1235,
];
const ADPCM: [u64; 48] = [
    0x7d66_d6aa_de0b_f6c9,
    0x5472_82c5_013d_20b9,
    0xa1f5_fc6b_bec4_cd4a,
    0x67eb_e1a4_0339_5969,
    0xfd9c_428d_114c_bff8,
    0x1333_789f_49d2_a9f7,
    0x528d_92ff_3a0a_bdc2,
    0x22f5_9076_a599_8581,
    0x1539_d079_c474_b8c5,
    0xfccc_9b17_7146_fa7c,
    0xb68d_50ae_d116_a366,
    0xb043_dd19_ed80_c081,
    0xf3b3_27fd_1524_97ad,
    0x8b7d_1912_819f_e9a9,
    0xb074_ce8f_79cd_7a6a,
    0x89ef_4f7c_bf48_6c62,
    0x02f4_a50e_2092_2728,
    0xec8a_62e7_0b5f_008d,
    0xc3f1_da95_6ed3_ee28,
    0x6f69_888c_cd69_3fcf,
    0x005f_f15d_bc1e_d181,
    0x5046_8c7d_6b32_0bb1,
    0x4008_6c39_c912_5476,
    0xbede_baff_0a84_4006,
    0x83b3_3020_687b_b23d,
    0xaa1c_ec2c_93da_949c,
    0x25f4_e353_acbb_abf9,
    0x6b4a_0ce1_b54e_9d1a,
    0xaf02_42e7_b895_3731,
    0x7249_a3f7_22e6_0fc4,
    0xf070_db2f_e145_29dc,
    0x2dea_ac5a_efef_8386,
    0x67ee_a7c2_0cc1_6e83,
    0x4230_9436_df35_0591,
    0x1631_75a6_1353_7b78,
    0xf5a8_2f5a_1a1d_6862,
    0xf02e_44cf_db89_3771,
    0x56cb_b4fd_f85b_17a5,
    0x1697_a3f3_edb3_8de4,
    0x08ea_d4fb_d12e_9cdd,
    0xeac3_459c_352e_bfa1,
    0x8bf9_5281_c509_0a32,
    0x9373_7274_c4dd_f1bd,
    0xc597_7676_4921_ebb2,
    0x6bc0_544a_65ba_69f9,
    0xf406_8d1d_451b_a570,
    0x2b46_3fe6_417d_f63d,
    0x572d_4723_0fec_a685,
];

const OPN_CSM: [u64; 16] = [
    0xbf94_967b_fb48_50a4,
    0x7acf_6a88_77b2_81c9,
    0x019e_8b7f_d931_7749,
    0x17fd_e977_90f2_cab4,
    0x3a01_d183_d1d4_995c,
    0x8afc_f1a2_40c0_4479,
    0x9364_5b64_ccaa_c06c,
    0xe268_6729_4c4c_7655,
    0xff4c_83d1_4061_96e8,
    0xf410_7e8c_d9a9_ea49,
    0x2348_64b8_7eb4_ea24,
    0x584b_0deb_28b1_b92c,
    0x0226_40f4_2b0e_bc7d,
    0x942c_830d_dfda_9de8,
    0x9586_9867_286a_084c,
    0x16f2_1647_dd46_a58d,
];

const OPNA_CSM: [u64; 32] = [
    0x7a54_4ea2_db28_e9b1,
    0x31f7_1d15_1f79_e355,
    0x146c_684a_7c17_9fd1,
    0x5d6b_70b8_d186_4179,
    0x1b9a_d1cc_fd65_a165,
    0xe20a_cf26_7d58_3391,
    0xd4d1_3e58_854b_e715,
    0x92e1_f226_ecd9_82bd,
    0x440c_f7ca_1022_8a79,
    0x6bfb_54bb_7504_d0a5,
    0x1c22_6113_f9fd_2f3d,
    0x6c34_619e_69fb_2105,
    0x47f1_cf1a_1f87_7f1d,
    0xa96f_ea84_f144_0771,
    0x69fe_8ba4_58e3_9b99,
    0xe6b2_175e_0d39_92f1,
    0xd08d_37b0_cdb0_2ddd,
    0xdb4c_51ca_a448_37b5,
    0xffe1_f330_dcb2_413d,
    0x296d_e5c1_7525_b21d,
    0x4703_ff8f_987c_ac61,
    0xf6cb_242e_fead_0491,
    0x68a3_e1f0_7005_da0d,
    0x13af_0193_04de_7259,
    0x05a8_6632_efa9_d93d,
    0x405f_c3a0_e133_1301,
    0xd159_f1ce_6c91_6ea1,
    0xaed4_9372_ff31_087d,
    0xe8d2_fcc7_6e45_62b5,
    0x6762_05c5_8936_dcf5,
    0x864b_edf4_9086_cffd,
    0xcea3_5b6e_9823_6bd9,
];

const FM_SSG: [u64; 24] = [
    0x92f6_82fd_62c0_be49,
    0x4eb7_1519_78e0_f879,
    0xde99_0449_c479_e975,
    0x0b70_7d4e_7b48_09e5,
    0x73d1_51db_3817_dc79,
    0x8231_5627_4a16_24dd,
    0x31a8_5b73_d775_22e5,
    0x0acf_3a1f_94ed_40cd,
    0x218f_c0aa_8756_2c9d,
    0x6641_c6fc_892b_d04d,
    0x4324_4fc8_da83_225d,
    0x594f_4286_0e1a_dee1,
    0x32de_465c_11bd_5d39,
    0x504d_74e6_dda7_58f1,
    0x9f6a_908b_d522_bbc1,
    0x6b37_d5fd_5ea6_0801,
    0xc0d3_109a_feb6_e72d,
    0xcb92_f56c_4f53_bcf9,
    0x8cbf_9068_2209_29ad,
    0x2e8e_11b0_d8e5_b715,
    0xbcf8_52f6_0e5d_cdf1,
    0xe2fb_43c7_c0d6_b395,
    0x38cc_6dc7_b69c_0ca1,
    0xdbdd_933b_e261_31dd,
];

const LOUD: [u64; 4] = [
    0x2db2_6892_8617_7899,
    0x6917_32ad_36d4_a0a1,
    0xab0c_bf6f_7e7c_4c71,
    0x553e_7b7f_d03d_e2d5,
];
