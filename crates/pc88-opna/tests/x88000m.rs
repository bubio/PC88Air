//! PCM of generated register programs, compared with X88000M's.
//!
//! The digests come from X88000M 1.0.11's `CPC88Opna`, given the same writes at the same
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
                // X88000M applies a period written while the timer runs from
                // the next overflow, but `Opna` applies it at once.
                write(Bank::Main, 0x27, 0);
                write(Bank::Main, 0x24, 0xe0 | random.byte());
                write(Bank::Main, 0x25, random.byte());
                write(Bank::Main, 0x26, random.byte());
                write(Bank::Main, 0x27, random.byte());
            }
            _ if random.one_in(2) => {
                // They round the count of a running timer differently.
                write(Bank::Main, 0x27, 0);
                events.push(Select(0x2d + random.below(3) as u8));
            }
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
                write(&mut events, 0x27, 0);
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
                // X88000M keeps EOS from an earlier playback, `Opna` clears it.
                write(&mut events, 0x10, 0x80);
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
                write(&mut events, 0x10, 0x80);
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
    0xbf33_5ac6_d3a8_02b5,
    0xa668_62e6_5844_e7ec,
    0xcd7f_fa78_9093_a610,
    0xa8d3_6af9_5c8f_ccfc,
    0xc99f_17c7_b426_89e8,
    0x6457_326d_f81f_5fd4,
    0x8e23_9325_e81d_36dd,
    0xc4cc_9018_180b_b285,
    0x4962_66d1_d56a_7841,
    0x1bcd_817a_1d7b_05a9,
    0x67b6_3e22_17e0_26ef,
    0x1e5b_99ec_39c8_ad54,
    0x7732_0cf7_acf7_2cd4,
    0x443b_7f68_a4b6_354c,
    0x8a0b_8e6e_742e_a044,
    0x352e_d6c2_98d2_dd2d,
    0x126d_c9d3_301d_d721,
    0x0cf6_b805_1a91_334f,
    0xdb01_a2a0_e5a4_0461,
    0x0b4c_da60_344c_bd65,
    0xeed2_9e50_bb5c_568a,
    0x4268_acbf_fdc7_8b65,
    0x849c_fc1f_c876_fcda,
    0x4a7b_da20_fd8a_49c1,
];
const OPNA_FM: [u64; 48] = [
    0xc790_2664_a8e5_ff10,
    0x1054_a3dd_59f2_d0cb,
    0x7f90_f071_99dd_5074,
    0xec68_13ec_200c_6c8f,
    0xe524_3f35_1f77_21c7,
    0x4749_3376_2c67_0740,
    0x01d5_227b_a2d7_5c90,
    0x1859_7011_76a2_32eb,
    0x43a0_bfce_44ac_9a59,
    0x8f6b_bcd5_9b6e_6bf2,
    0xec51_f6f3_c2e2_b6ed,
    0x8ae5_9687_18b2_0ae7,
    0x061e_1599_859f_75dc,
    0x0147_5544_2ea4_ec09,
    0x3cc6_ec71_de11_2437,
    0x4f93_73e2_90a7_66e1,
    0x45ca_15fc_c51f_0996,
    0x9626_65cf_4508_9866,
    0xeea2_8521_8dd6_8d72,
    0x1266_61ec_d793_8972,
    0xf37b_0801_8fe0_73ce,
    0x4e57_dd59_9bb0_a011,
    0x2bcb_581b_07c1_77c9,
    0xd84b_c64c_201a_0280,
    0xea77_aa40_440a_7131,
    0x811a_337a_92df_baac,
    0x7b75_ce06_f749_3dce,
    0x3e2d_c4a6_e333_b2a3,
    0xa1bd_a117_13da_8fbf,
    0x00d1_91c1_4295_c017,
    0xe7ee_1cdc_f5ba_8c71,
    0x30ca_6b3a_9495_2a20,
    0x0ef1_b309_219f_2e43,
    0x193a_4ba4_9ccb_be81,
    0x8592_cb79_bd1f_3dad,
    0x659f_62d9_52c8_9d55,
    0x153d_bbc5_c46e_1ef5,
    0xb90f_5159_858b_aed9,
    0xfc88_4a98_408d_2efa,
    0x3771_6df5_f210_96c4,
    0x71ea_16e2_5711_dcba,
    0x07ec_8ee5_3eff_ce69,
    0x303a_67fe_e856_4eb4,
    0xdbf8_5bc8_3efc_6fec,
    0x8812_f0dd_92cd_9360,
    0x1c85_babb_dc24_3943,
    0x5a62_310d_3bf8_4279,
    0xa313_cd8b_71fd_a5db,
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
    0x72e4_800b_7067_9518,
    0xae67_8f09_c996_bc65,
    0x831a_1a37_6d80_aa40,
    0x069c_0623_b52a_2309,
    0x0d67_7978_65a4_4227,
    0x5860_d693_663a_7926,
    0x0628_d640_1ec1_13a7,
    0x46e8_7597_edaa_79bf,
    0xb5e6_20dd_2352_9487,
    0x17a8_6055_8d7e_2919,
    0xb25f_e969_cdb6_ea09,
    0x6638_4ff8_c235_4822,
    0x5898_41b1_54e1_5345,
    0xd7b1_35f1_fad7_84c1,
    0xc85d_c99c_3e40_d059,
    0x83e9_1d54_fbd1_6bd5,
    0x40c2_381e_a495_71bc,
    0xb497_821b_2940_fb82,
    0x8dec_138f_73d0_6700,
    0xcdc4_4dc2_a122_8c81,
    0x5727_cf5d_519c_507d,
    0xdae2_3dea_1672_459a,
    0x7a0f_f725_6778_ace1,
    0xa454_3fa4_8281_cfcd,
    0x8918_ac58_5f7f_8829,
    0x7fe9_a515_e70d_f4fd,
    0x9700_874d_7558_1c25,
    0xd4f7_9457_cbb5_0955,
    0x2f5e_5c55_7d8a_2e56,
    0x4d4e_d2db_7ca2_cc07,
    0x31e8_6293_df1f_2803,
    0x1fb9_82c9_10bb_f3f6,
    0x9f06_3e18_88a1_0a79,
    0x60dc_c935_1dfc_1782,
    0x5e12_e1c0_8f24_73c2,
    0xf579_b7fc_7327_c335,
    0xc178_f75d_d90e_1bb1,
    0x785c_4198_b5f0_ff69,
    0xafe6_8ff6_04d9_ea00,
    0x552c_b1b7_e4bf_cca5,
    0x544e_079c_c7c3_bd41,
    0x3660_6440_cc26_56fc,
    0xfc0a_d916_e5fe_2a4b,
    0xaf15_7f2a_369f_a31e,
    0xabdb_e7b7_84c4_71e6,
    0xba21_d01b_64dd_1fd5,
    0xb1bc_ea41_e7c5_5bc1,
    0x8fcc_6feb_eed0_774d,
];

const OPN_CSM: [u64; 16] = [
    0x0a57_3275_e86d_bb28,
    0x09a5_3866_ef47_3c88,
    0x796e_0e5f_c3a4_a179,
    0x736b_ecb4_70d7_c431,
    0xef03_cf97_6571_d2fc,
    0xb312_7505_0aa4_aab5,
    0x742c_128a_663a_c5e8,
    0xecc7_6034_4fc7_c82d,
    0xa9f2_fbf9_78a0_29b0,
    0x9188_351c_2c73_c01d,
    0xccf9_a69b_d4fa_c3ac,
    0x60bb_eb22_0a99_3a59,
    0xe82c_2dca_6cf1_efd0,
    0xebde_146c_0cc2_6521,
    0xc0a0_2199_4ce1_8b1d,
    0xc017_8341_0c5d_1e44,
];

const OPNA_CSM: [u64; 32] = [
    0x0f9a_2703_8b8e_5b35,
    0x8033_22c5_7800_a5ad,
    0x8961_5c1d_62d1_fc51,
    0x1b1f_c313_06c8_0c1d,
    0xe09c_878c_a9df_99c9,
    0x3f71_122c_8b2a_78b5,
    0xdba3_152b_48f1_c149,
    0x80be_b7eb_2a50_cbe5,
    0xb1d7_f713_8d22_5975,
    0xc08e_9b02_d872_2c29,
    0xa023_b5d4_c359_e541,
    0x3cd7_b92c_835b_0a4d,
    0xd357_f1e9_2a35_ad61,
    0x681a_a3b3_ee5b_012d,
    0x5848_0fb6_c077_7ea5,
    0x6b2e_3fb6_813f_f4fd,
    0x4dbc_36de_1969_af5d,
    0x3b57_8925_8e90_ef15,
    0x5dff_3ea9_d717_9ded,
    0x1252_5c4f_3780_6c4d,
    0x7fbe_ed3f_fe46_5449,
    0xa7f6_4ad8_ee3d_f985,
    0x628e_8acf_a751_6695,
    0x5317_fa03_27d4_f45d,
    0xc755_2f04_ae65_d8ad,
    0xfd24_2cc0_3833_37e5,
    0x4fe2_f950_820f_64a9,
    0x4caf_12f3_305f_6bd1,
    0x123b_fd98_bce8_2b51,
    0x0fa7_a301_bec7_43c5,
    0x3e53_b111_9687_db41,
    0x4387_ffe9_00c1_5c19,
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
