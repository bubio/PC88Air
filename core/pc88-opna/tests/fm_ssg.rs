use pc88_opna::{Bank, Opna, PcmSample, SoundChip};
use pc88_time::ClockRatio;
use std::num::NonZeroU64;

fn chip(scale: u64) -> Opna {
    Opna::new(ClockRatio::new(1, NonZeroU64::new(scale).unwrap()))
}

fn write(chip: &mut Opna, bank: Bank, address: u8, value: u8) {
    chip.select_address(bank, address);
    chip.write_data(bank, value);
}

fn render(chip: &mut Opna, ticks: u64) -> Vec<PcmSample> {
    let mut samples = Vec::new();
    chip.advance_ticks_with_audio(ticks, |sample| samples.push(sample))
        .unwrap();
    samples
}

#[test]
fn ssg_dac_mixer_volume_and_timestamps_are_independent_of_fm() {
    let mut opna = chip(1);
    write(&mut opna, Bank::Main, 7, 0x3f);
    write(&mut opna, Bank::Main, 8, 15);
    write(&mut opna, Bank::Main, 9, 14);
    write(&mut opna, Bank::Extended, 8, 0);
    assert_eq!(opna.read_data(Bank::Main), 14);
    let samples = render(&mut opna, 250);
    let times: Vec<_> = samples.iter().map(|sample| sample.tick.value()).collect();
    assert_eq!(times, [84, 167, 250]);
    assert!(
        samples
            .iter()
            .all(|sample| (sample.left, sample.right) == (13_664, 13_664))
    );
    write(&mut opna, Bank::Main, 8, 0);
    write(&mut opna, Bank::Main, 9, 0);
    assert!(
        render(&mut opna, 250)
            .iter()
            .all(|sample| sample.left == 0 && sample.right == 0)
    );
}

#[test]
fn ssg_reset_registers_keep_the_first_volume_write_silent() {
    // The reset mixer enables every tone, and a zero period holds it low.
    // Seena raises the volume like this long before it writes a period.
    for sound_chip in [SoundChip::Ym2203, SoundChip::Ym2608] {
        for scale in [1, 2] {
            for mixer in [None, Some(0x3e)] {
                let ratio = ClockRatio::new(1, NonZeroU64::new(scale).unwrap());
                let mut opna = Opna::with_chip(ratio, sound_chip);
                for address in [0, 1, 7] {
                    opna.select_address(Bank::Main, address);
                    assert_eq!(opna.read_data(Bank::Main), 0);
                }

                if let Some(mixer) = mixer {
                    write(&mut opna, Bank::Main, 7, mixer);
                }
                write(&mut opna, Bank::Main, 8, 15);
                let pcm = render(&mut opna, 500 * scale);
                let actual: Vec<_> = pcm.iter().map(|s| (s.left, s.right)).collect();
                assert_eq!(actual, [(0, 0); 6], "{sound_chip:?} {scale} {mixer:?}");
            }
        }
    }
}

#[test]
fn ssg_matches_reference_with_writes_between_pcm_samples() {
    let start_tone = |opn: &mut Opna| {
        for (reg, value) in [(0, 2), (7, 0x3e), (8, 15)] {
            write(opn, Bank::Main, reg, value);
        }
    };
    for chip in [SoundChip::Ym2203, SoundChip::Ym2608] {
        let make = || Opna::with_chip(ClockRatio::new(1, NonZeroU64::MIN), chip);
        let mut opn = make();
        opn.advance_ticks(40).unwrap();
        start_tone(&mut opn);
        let mut samples = render(&mut opn, 503);
        write(&mut opn, Bank::Main, 0, 3);
        samples.extend(render(&mut opn, 457));
        let expected = [8000, 8000, 0, 0, 8000, 0, 0, 8000, 8000, 8000, 8000, 0];
        let stereo: Vec<_> = samples.iter().map(|s| (s.left, s.right)).collect();
        assert_eq!(stereo, expected.map(|s| (s, s)), "{chip:?}");

        let mut discarded = make();
        discarded.advance_ticks(40).unwrap();
        start_tone(&mut discarded);
        discarded.advance_ticks(503).unwrap();
        write(&mut discarded, Bank::Main, 0, 3);
        assert_eq!(render(&mut discarded, 457), samples[6..], "{chip:?}");
    }
}

#[test]
fn ssg_envelope_period_preserves_the_other_latched_byte() {
    for sound_chip in [SoundChip::Ym2203, SoundChip::Ym2608] {
        for scale in [1, 2] {
            for (period_writes, expected) in
                [([(11, 0), (12, 1)], 5664), ([(12, 1), (11, 0)], 4765)]
            {
                let ratio = ClockRatio::new(1, NonZeroU64::new(scale).unwrap());
                let mut opna = Opna::with_chip(ratio, sound_chip);
                for (address, value) in [(7, 0x3f), (8, 16)].into_iter().chain(period_writes) {
                    write(&mut opna, Bank::Main, address, value);
                }
                write(&mut opna, Bank::Main, 13, 0);
                let sample = render(&mut opna, 12_500 * scale)[147];
                assert_eq!(
                    (sample.left, sample.right),
                    (expected, expected),
                    "{sound_chip:?} {scale} {period_writes:?}"
                );
            }
        }
    }
}

#[test]
fn ssg_tone_noise_and_envelope_are_driven_by_the_main_registers() {
    let mut opna = chip(1);
    write(&mut opna, Bank::Main, 0, 125);
    write(&mut opna, Bank::Main, 7, 0x3e);
    write(&mut opna, Bank::Main, 8, 15);
    let samples = render(&mut opna, 40_000);
    let rises: Vec<_> = samples
        .windows(2)
        .filter(|pair| pair[0].left == 0 && pair[1].left != 0)
        .map(|pair| pair[1].tick.value())
        .collect();
    assert!(rises.len() >= 8);
    assert!(rises.windows(2).all(|pair| pair[1] - pair[0] == 4_000));

    write(&mut opna, Bank::Main, 6, 1);
    write(&mut opna, Bank::Main, 7, 0x37);
    let noise = render(&mut opna, 20_000);
    assert!(noise.iter().any(|sample| sample.left == 0));
    assert!(noise.iter().any(|sample| sample.left == 8_000));

    write(&mut opna, Bank::Main, 7, 0x3f);
    write(&mut opna, Bank::Main, 8, 0x10);
    write(&mut opna, Bank::Main, 11, 100);
    write(&mut opna, Bank::Main, 13, 9);
    assert_eq!(render(&mut opna, 84)[0].left, 8_000);
    assert!(
        render(&mut opna, 55_000)
            .last()
            .is_some_and(|sample| sample.left == 0)
    );
    write(&mut opna, Bank::Main, 13, 9);
    assert_eq!(render(&mut opna, 84)[0].left, 8_000);
}

fn carrier(chip: &mut Opna, bank: Bank, channel: u8, pan: u8) {
    for (address, value) in [
        (0x3c, 1),
        (0x4c, 0),
        (0x5c, 31),
        (0x6c, 0),
        (0x7c, 0),
        (0x8c, 15),
        (0xa4, 0x22),
        (0xa0, 0),
        (0xb0, 7),
        (0xb4, pan),
    ] {
        write(chip, bank, address + channel, value);
    }
}

fn left_peak(samples: &[PcmSample]) -> i16 {
    samples
        .iter()
        .map(|sample| sample.left.abs())
        .max()
        .unwrap()
}

#[test]
fn fm_interpolates_between_synthesis_steps_at_the_pcm_boundary() {
    for scale in [1, 2] {
        let mut opna = chip(scale);
        carrier(&mut opna, Bank::Main, 0, 0xc0);
        for (address, value) in [
            (0x30, 1),
            (0x40, 35),
            (0x50, 31),
            (0x60, 0),
            (0x70, 0),
            (0x80, 15),
            (0xb0, 0x30),
            (0x28, 0x90),
        ] {
            write(&mut opna, Bank::Main, address, value);
        }
        let samples = render(&mut opna, 10_000 * scale);
        let expected = [5367, 5475, 5585, 5683, 5770];
        let stereo: Vec<_> = samples[34..39].iter().map(|s| (s.left, s.right)).collect();
        assert_eq!(stereo, expected.map(|s| (s, s)));
    }
}

#[test]
fn fm_renders_each_channel_and_releases_on_the_main_key_write() {
    for (bank, base, pan) in [(Bank::Main, 0, 0x80), (Bank::Extended, 4, 0x40)] {
        for channel in 0..3 {
            let mut opna = chip(1);
            carrier(&mut opna, bank, channel, pan);
            if bank == Bank::Extended {
                write(&mut opna, Bank::Main, 0x29, 0x9f);
            }
            write(&mut opna, Bank::Main, 0x28, 0x80 | (base + channel));
            let samples = render(&mut opna, 160_000);
            let signal = |sample: &PcmSample| if base == 0 { sample.left } else { sample.right };
            let other = |sample: &PcmSample| if base == 0 { sample.right } else { sample.left };
            assert!(samples.iter().all(|sample| other(sample) == 0));
            let crossings = samples
                .windows(2)
                .filter(|pair| signal(&pair[0]) <= 0 && signal(&pair[1]) > 0)
                .count();
            assert!(
                (8..=9).contains(&crossings),
                "{bank:?}/{channel}: {crossings}"
            );
            write(&mut opna, Bank::Main, 0x28, base + channel);
            assert!(
                render(&mut opna, 200_000)
                    .iter()
                    .rev()
                    .take(128)
                    .all(|s| signal(s) == 0)
            );
        }
    }
}

#[test]
fn extended_key_assignment_requires_sch_on() {
    let mut opna = chip(1);
    carrier(&mut opna, Bank::Extended, 0, 0x80);
    write(&mut opna, Bank::Main, 0x28, 0x84);
    assert_eq!(left_peak(&render(&mut opna, 40_000)), 0);
    write(&mut opna, Bank::Main, 0x29, 0x9f);
    assert_eq!(left_peak(&render(&mut opna, 40_000)), 0);
    write(&mut opna, Bank::Main, 0x28, 0x84);
    assert!(left_peak(&render(&mut opna, 40_000)) > 0);
    write(&mut opna, Bank::Main, 0x29, 0x1f);
    let samples = render(&mut opna, 40_000);
    assert_eq!([samples[0].left, samples[1].left], [5668, 923]);
    assert_eq!(left_peak(&samples[2..]), 0);
}

#[test]
fn total_level_matches_yamaha_relative_attenuation() {
    let mut opna = chip(1);
    carrier(&mut opna, Bank::Main, 0, 0x80);
    write(&mut opna, Bank::Main, 0x28, 0x80);
    let maximum = f64::from(left_peak(&render(&mut opna, 80_000)));
    assert!(maximum > 0.0);
    for (level, expected_db) in [(1, 0.75), (4, 3.0), (8, 6.0), (16, 12.0), (32, 24.0)] {
        write(&mut opna, Bank::Main, 0x4c, level);
        let samples = render(&mut opna, 80_000);
        // Ignore interpolation from the previous level.
        let peak = f64::from(left_peak(&samples[2..]));
        let attenuation = 20.0 * (maximum / peak).log10();
        assert!(
            (attenuation - expected_db).abs() < 0.15,
            "{level}: {attenuation}"
        );
    }
    write(&mut opna, Bank::Main, 0x4c, 127);
    let samples = render(&mut opna, 80_000);
    assert_eq!(left_peak(&samples[2..]), 0);
}

#[test]
fn sustained_carrier_peak_and_release_match_the_x88000m_comparison() {
    for (bank, key, pan) in [(Bank::Main, 0, 0x80), (Bank::Extended, 4, 0x40)] {
        let mut opna = chip(1);
        carrier(&mut opna, bank, 0, pan);
        if bank == Bank::Extended {
            write(&mut opna, Bank::Main, 0x29, 0x9f);
        }
        let signal = |s: &PcmSample| if pan == 0x80 { s.left } else { s.right };
        write(&mut opna, Bank::Main, 0x28, 0x80 | key);
        let tone = render(&mut opna, 800_000);
        assert_eq!(tone.iter().map(|s| signal(s).abs()).max(), Some(6554));
        write(&mut opna, Bank::Main, 0x28, key);
        let release = render(&mut opna, 800_000);
        let tail = release
            .iter()
            .rposition(|sample| signal(sample) != 0)
            .unwrap()
            + 1;
        assert!(tail.abs_diff(141) <= 2, "{bank:?}: {tail}");
    }
}

#[test]
fn carrier_attack_reaches_half_amplitude_at_x88000m_rate() {
    for (attack, reference_frame) in [(12, 4597), (18, 610), (24, 134), (31, 20)] {
        let mut opna = chip(1);
        carrier(&mut opna, Bank::Main, 0, 0x80);
        write(&mut opna, Bank::Main, 0x5c, attack);
        write(&mut opna, Bank::Main, 0x28, 0x80);
        let frame = render(&mut opna, 1_600_000)
            .iter()
            .position(|sample| sample.left.abs() >= 3277)
            .unwrap()
            + 1;
        assert!(frame.abs_diff(reference_frame) <= 2, "AR {attack}: {frame}");
    }
}

#[test]
fn ym2203_renders_fm_in_mono_and_ignores_opna_ports() {
    for scale in [1, 2] {
        let mut opn = Opna::with_chip(
            ClockRatio::new(1, NonZeroU64::new(scale).unwrap()),
            SoundChip::Ym2203,
        );
        carrier(&mut opn, Bank::Main, 0, 0x80);
        write(&mut opn, Bank::Main, 0x29, 0x9f);
        carrier(&mut opn, Bank::Extended, 0, 0x40);
        write(&mut opn, Bank::Main, 0x28, 0x84);
        assert_eq!(left_peak(&render(&mut opn, 40_000 * scale)), 0);
        assert_eq!(opn.read_data(Bank::Extended), 0xff);
        assert_eq!(opn.read_status(Bank::Extended), 0xff);

        write(&mut opn, Bank::Main, 0x28, 0x80);
        let mono = render(&mut opn, 80_000 * scale);
        assert_eq!(left_peak(&mono), 8192);
        assert!(mono.iter().all(|sample| sample.left == sample.right));
    }
}

#[test]
fn key_off_attenuation_increases_with_release_rate() {
    let mut peaks = Vec::new();
    for rr in [0, 8, 15] {
        let mut opna = chip(1);
        carrier(&mut opna, Bank::Main, 0, 0x80);
        write(&mut opna, Bank::Main, 0x8c, rr);
        write(&mut opna, Bank::Main, 0x28, 0x80);
        let held = left_peak(&render(&mut opna, 80_000));
        assert!(held > 0);
        write(&mut opna, Bank::Main, 0x28, 0);
        opna.advance_ticks(20_000).unwrap();
        peaks.push(left_peak(&render(&mut opna, 20_000)));
    }
    assert!(peaks[0] > peaks[1] && peaks[1] > peaks[2], "{peaks:?}");
    assert_eq!(peaks[2], 0);
}

#[test]
fn release_advances_by_equal_decibels_over_equal_time_windows() {
    let playback = |release| {
        let mut opna = chip(1);
        carrier(&mut opna, Bank::Main, 0, 0x80);
        write(&mut opna, Bank::Main, 0x8c, 8);
        write(&mut opna, Bank::Main, 0x28, 0x80);
        opna.advance_ticks(80_000).unwrap();
        if release {
            write(&mut opna, Bank::Main, 0x28, 0);
        }
        render(&mut opna, 80_000)
    };
    let held = playback(false);
    let released = playback(true);
    let crest = held[..221]
        .iter()
        .enumerate()
        .max_by_key(|(_, sample)| sample.left.abs())
        .unwrap()
        .0;
    let attenuation = [0, 1, 2, 3].map(|periods| {
        let index = crest + 221 * periods;
        let steady = f64::from(held[index].left.abs());
        let fading = f64::from(released[index].left.abs());
        assert!(fading > 0.0);
        20.0 * (steady / fading).log10()
    });
    let first = attenuation[1] - attenuation[0];
    assert!(first > 0.0);
    for pair in attenuation[1..].windows(2) {
        assert!((pair[1] - pair[0] - first).abs() < 0.4, "{attenuation:?}");
    }
}

#[test]
fn zero_sustain_level_skips_decay_and_steps_sustain_on_the_next_fm_tick() {
    let run = |decay| {
        let mut opna = chip(1);
        carrier(&mut opna, Bank::Main, 0, 0x80);
        write(&mut opna, Bank::Main, 0xa0, 0x80);
        write(&mut opna, Bank::Main, 0x6c, decay);
        write(&mut opna, Bank::Main, 0x7c, 31);
        write(&mut opna, Bank::Main, 0x28, 0x80);
        render(&mut opna, 20_000)
    };
    let no_decay = run(0);
    assert!(no_decay == run(1) && no_decay == run(31));
    let opening: Vec<_> = no_decay[..6].iter().map(|sample| sample.left).collect();
    assert_eq!(opening, [0, 218, 442, 636, 828, 988]);
    assert_eq!(no_decay.last().unwrap().left, 0);
}

#[test]
fn audio_is_identical_across_batches_and_cpu_clock_modes() {
    let configure = |opna: &mut Opna| {
        carrier(opna, Bank::Extended, 0, 0xc0);
        write(opna, Bank::Main, 0x29, 0x9f);
        write(opna, Bank::Main, 0x28, 0x84);
        write(opna, Bank::Main, 6, 3);
        write(opna, Bank::Main, 7, 0x37);
        write(opna, Bank::Main, 8, 6);
    };
    let mut whole = chip(1);
    let mut split = chip(2);
    configure(&mut whole);
    configure(&mut split);
    let expected = render(&mut whole, 40_000);
    let actual: Vec<_> = [1, 166, 500, 10_003, 69_330]
        .into_iter()
        .flat_map(|ticks| render(&mut split, ticks))
        .collect();
    assert_eq!(actual.len(), expected.len());
    for (slow, fast) in expected.iter().zip(actual) {
        assert_eq!(fast.tick.value(), slow.tick.value() * 2);
        assert_eq!((fast.left, fast.right), (slow.left, slow.right));
    }
}

#[test]
fn low_f_number_tracks_the_x88000m_phase_increment() {
    let mut opna = chip(1);
    carrier(&mut opna, Bank::Main, 0, 0x80);
    write(&mut opna, Bank::Main, 0xa4, 0);
    write(&mut opna, Bank::Main, 0xa0, 25);
    write(&mut opna, Bank::Main, 0x28, 0x80);
    let pcm = render(&mut opna, 24_000_000);
    let crossings: Vec<_> = pcm
        .windows(2)
        .enumerate()
        .filter_map(|(i, pair)| (pair[0].left <= 0 && pair[1].left > 0).then_some(i + 1))
        .collect();
    assert_eq!(crossings, [1, 72465, 144929, 217392]);
}

#[test]
fn signed_detune_matches_the_x88000m_pitch_for_multiple_two() {
    let frequency = |detune_multiple| {
        let mut opna = chip(1);
        carrier(&mut opna, Bank::Main, 0, 0x80);
        write(&mut opna, Bank::Main, 0x3c, detune_multiple);
        write(&mut opna, Bank::Main, 0xa4, 0x38);
        write(&mut opna, Bank::Main, 0xa0, 0x20);
        write(&mut opna, Bank::Main, 0x28, 0x80);
        let pcm = render(&mut opna, 4_000_000);
        let crossings: Vec<_> = pcm
            .windows(2)
            .enumerate()
            .filter_map(|(i, pair)| (pair[0].left <= 0 && pair[1].left > 0).then_some(i))
            .collect();
        let elapsed = crossings.last().unwrap() - crossings[0];
        48_000.0 * (crossings.len() - 1) as f64 / elapsed as f64
    };
    for (register, reference) in [(0x02, 216.668), (0x32, 218.995), (0x72, 214.344)] {
        let actual = frequency(register);
        assert!(
            (actual - reference).abs() < 0.02,
            "{register:02x}: {actual}"
        );
    }
}

#[test]
fn fm_pitch_high_byte_is_latched_until_the_low_byte_is_written() {
    let mut opna = chip(1);
    let mut reference = chip(1);
    for device in [&mut opna, &mut reference] {
        carrier(device, Bank::Main, 0, 0x80);
        write(device, Bank::Main, 0x28, 0x80);
    }
    write(&mut opna, Bank::Main, 0xa4, 0x2a);
    assert_eq!(render(&mut opna, 160_000), render(&mut reference, 160_000));
    write(&mut opna, Bank::Main, 0xa0, 0);
    let actual = render(&mut opna, 160_000);
    let crossings = actual
        .windows(2)
        .filter(|pair| pair[0].left <= 0 && pair[1].left > 0)
        .count();
    assert!((17..=18).contains(&crossings), "{crossings}");
}

#[test]
fn channel_three_slot_frequency_mode_leaves_channel_six_pcm_unchanged() {
    for scale in [1, 2] {
        let play = |special_mode, upper_writes| {
            let mut opna = chip(scale);
            carrier(&mut opna, Bank::Extended, 2, 0xc0);
            for (register, value) in [(0x32, 1), (0x42, 0), (0x52, 31)] {
                write(&mut opna, Bank::Extended, register, value);
            }
            write(&mut opna, Bank::Main, 0x29, 0x80);
            write(&mut opna, Bank::Main, 0x28, 0x16);
            opna.advance_ticks(20_000 * scale).unwrap();
            write(&mut opna, Bank::Main, 0x27, special_mode);
            if upper_writes {
                write(&mut opna, Bank::Extended, 0xad, 0x2a);
                write(&mut opna, Bank::Extended, 0xa9, 0x80);
            }
            render(&mut opna, 40_000 * scale)
        };
        let reference = play(0, false);
        assert!(left_peak(&reference) > 0);
        for mode in [0x40, 0x80] {
            for upper_writes in [false, true] {
                assert!(
                    play(mode, upper_writes) == reference,
                    "clock scale {scale}, mode {mode:#04x}, upper writes {upper_writes}"
                );
            }
        }
    }
}

#[test]
fn fm_ssg_envelope_holds_the_selected_endpoint_then_releases() {
    let run = |shape| {
        let mut opna = chip(1);
        carrier(&mut opna, Bank::Main, 0, 0x80);
        write(&mut opna, Bank::Main, 0x6c, 31);
        write(&mut opna, Bank::Main, 0x7c, 31);
        write(&mut opna, Bank::Main, 0x8c, 0x1f);
        write(&mut opna, Bank::Main, 0x9c, shape);
        write(&mut opna, Bank::Main, 0x28, 0x80);
        // Let the envelope settle before checking the held endpoint.
        opna.advance_ticks(160_000).unwrap();
        opna
    };
    let mut silent_hold = run(0x09);
    let mut loud_hold = run(0x0b);
    assert!(
        render(&mut silent_hold, 40_000)
            .iter()
            .all(|sample| sample.left == 0)
    );
    assert!(
        render(&mut loud_hold, 40_000)
            .iter()
            .any(|sample| sample.left.abs() > 3_000)
    );
    write(&mut loud_hold, Bank::Main, 0x28, 0);
    assert!(
        render(&mut loud_hold, 160_000)
            .iter()
            .rev()
            .take(64)
            .all(|sample| sample.left == 0)
    );
}

#[test]
fn fm_ssg_restores_the_inverted_envelope_when_reenabled() {
    for (sound_chip, short_gap, long_gap) in [
        (
            SoundChip::Ym2203,
            [554, 1788, 1982, 2207],
            [5038, 6165, 6340, 6538],
        ),
        (
            SoundChip::Ym2608,
            [443, 1430, 1585, 1766],
            [4030, 4932, 5072, 5231],
        ),
    ] {
        for scale in [1, 2] {
            for (shape, reenable_at, sample_offset, expected) in [
                (0x0c, 16_013, 0, short_gap),
                (0x0d, 16_013, 0, short_gap),
                (0x0c, 120_000, 1, long_gap),
            ] {
                let ratio = ClockRatio::new(1, NonZeroU64::new(scale).unwrap());
                let mut opna = Opna::with_chip(ratio, sound_chip);
                carrier(&mut opna, Bank::Main, 0, 0xc0);
                for (address, value) in [(0xa0, 0x80), (0x6c, 31), (0x7c, 31), (0x8c, 0x1a)] {
                    write(&mut opna, Bank::Main, address, value);
                }
                write(&mut opna, Bank::Main, 0x9c, shape);
                write(&mut opna, Bank::Main, 0x28, 0x80);
                opna.advance_ticks(12_003 * scale).unwrap();
                write(&mut opna, Bank::Main, 0x9c, 0);
                opna.advance_ticks((reenable_at - 12_003) * scale).unwrap();
                write(&mut opna, Bank::Main, 0x9c, shape);
                let pcm = render(&mut opna, 500 * scale);
                let actual: Vec<_> = pcm[sample_offset..sample_offset + 4]
                    .iter()
                    .map(|s| (s.left, s.right))
                    .collect();
                assert_eq!(
                    actual,
                    expected.map(|s| (s, s)),
                    "{sound_chip:?} {scale} {shape:#04x}"
                );
            }
        }
    }
}

#[test]
fn fm_ssg_key_off_keeps_unused_envelope_steps() {
    for (sound_chip, expected) in [
        (SoundChip::Ym2203, [3778, 3489, 3237, 2985]),
        (SoundChip::Ym2608, [3023, 2792, 2590, 2389]),
    ] {
        for scale in [1, 2] {
            let ratio = ClockRatio::new(1, NonZeroU64::new(scale).unwrap());
            let mut opna = Opna::with_chip(ratio, sound_chip);
            carrier(&mut opna, Bank::Main, 0, 0xc0);
            for (address, value) in [
                (0xa0, 0x80),
                (0x6c, 31),
                (0x7c, 31),
                (0x8c, 0x2a),
                (0x9c, 0x0b),
                (0x28, 0x80),
            ] {
                write(&mut opna, Bank::Main, address, value);
            }
            opna.advance_ticks(80_000 * scale).unwrap();
            write(&mut opna, Bank::Main, 0x28, 0);
            let samples = render(&mut opna, 500 * scale);
            let actual: Vec<_> = samples[1..5].iter().map(|s| (s.left, s.right)).collect();
            assert_eq!(actual, expected.map(|s| (s, s)), "{sound_chip:?} {scale}");
        }
    }
}

#[test]
fn channel_three_csm_is_triggered_by_timer_a_without_a_manual_key() {
    let mut opna = chip(1);
    carrier(&mut opna, Bank::Main, 2, 0x80);
    write(&mut opna, Bank::Main, 0x24, 0xf0);
    write(&mut opna, Bank::Main, 0x27, 0x81);
    assert!(
        render(&mut opna, 64 * 72)
            .iter()
            .all(|sample| sample.left == 0)
    );
    let after_wrap = render(&mut opna, 40_000);
    assert!(after_wrap.iter().any(|sample| sample.left != 0));
    assert_eq!(opna.read_status(Bank::Main), 0);
}

#[test]
fn csm_pulse_survives_mode_clear_before_synthesis_and_then_releases() {
    for (chip, first) in [(SoundChip::Ym2203, 74), (SoundChip::Ym2608, 59)] {
        let mut opna = Opna::with_chip(ClockRatio::new(1, NonZeroU64::MIN), chip);
        carrier(&mut opna, Bank::Main, 2, 0x80);
        write(&mut opna, Bank::Main, 0x24, 0xfd);
        write(&mut opna, Bank::Main, 0x25, 2);
        write(&mut opna, Bank::Main, 0x27, 0x81);
        let mut samples = render(&mut opna, 721);
        write(&mut opna, Bank::Main, 0x27, 0);
        samples.extend(render(&mut opna, 84_279));
        assert!(samples[..8].iter().all(|s| s.left == 0));
        assert_eq!(samples[8].left, first);
        assert_eq!(samples.iter().rposition(|s| s.left != 0), Some(178));
    }
}

#[test]
fn audio_and_clock_state_remain_aligned_when_some_samples_are_discarded() {
    let make = || {
        let mut opna = Opna::new(ClockRatio::new(4, NonZeroU64::new(3).unwrap()));
        carrier(&mut opna, Bank::Main, 0, 0x80);
        write(&mut opna, Bank::Main, 0x28, 0x80);
        write(&mut opna, Bank::Main, 6, 3);
        write(&mut opna, Bank::Main, 7, 0x37);
        write(&mut opna, Bank::Main, 8, 6);
        opna
    };
    let mut whole = make();
    let mut split = make();
    split.advance_ticks(320).unwrap();
    let expected: Vec<_> = render(&mut whole, 20_000)
        .into_iter()
        .filter(|sample| sample.tick.value() > 320)
        .collect();
    assert_eq!(render(&mut split, 19_680), expected);
}

#[test]
fn selecting_the_prescaler_changes_ssg_pitch_without_changing_pcm_cadence() {
    let mut opna = chip(1);
    let mut faster = chip(1);
    for device in [&mut opna, &mut faster] {
        write(device, Bank::Main, 0, 125);
        write(device, Bank::Main, 7, 0x3e);
        write(device, Bank::Main, 8, 15);
    }
    faster.select_address(Bank::Main, 0x2e);
    let normal = render(&mut opna, 40_000);
    let fast = render(&mut faster, 40_000);
    assert!(
        normal
            .iter()
            .zip(&fast)
            .all(|(normal, fast)| normal.tick == fast.tick)
    );
    let rising_edges = |samples: &[PcmSample]| {
        samples
            .windows(2)
            .filter(|pair| pair[0].left == 0 && pair[1].left != 0)
            .count()
    };
    assert_eq!(rising_edges(&normal), 9);
    assert_eq!(rising_edges(&fast), 19);
}

#[test]
fn fm_lfo_only_changes_channels_with_modulation_sensitivity() {
    let run = |lfo: u8, sensitivity: u8| {
        let mut opna = chip(1);
        carrier(&mut opna, Bank::Main, 0, 0x80 | sensitivity);
        write(&mut opna, Bank::Main, 0x6c, 0x80);
        write(&mut opna, Bank::Main, 0x22, lfo);
        write(&mut opna, Bank::Main, 0x28, 0x80);
        render(&mut opna, 80_000)
    };
    let unmodulated = run(0x07, 0x37);
    assert_eq!(run(0x0f, 0), unmodulated);
    assert_ne!(run(0x0f, 0x37), unmodulated);
}

#[test]
fn ym2608_lfo_matches_reference_after_disable_and_rate_change() {
    for (sensitivity, expected) in [
        (0x07, [-6034, 3227, -6135, 6501, 5182, -3375]),
        (0x30, [-1449, 784, -3340, 6413, 4716, -3972]),
        (0x37, [-1605, 1091, -3453, 6501, 5140, -3267]),
    ] {
        let mut opna = chip(1);
        carrier(&mut opna, Bank::Main, 0, 0x80 | sensitivity);
        write(&mut opna, Bank::Main, 0x6c, 0x80);
        write(&mut opna, Bank::Main, 0x22, 0x0f);
        write(&mut opna, Bank::Main, 0x28, 0x80);
        let mut samples = render(&mut opna, 123_456);
        write(&mut opna, Bank::Main, 0x22, 0);
        samples.extend(render(&mut opna, 9_875));
        write(&mut opna, Bank::Main, 0x22, 0x0b);
        samples.extend(render(&mut opna, 46_669));
        let actual = [367, 899, 1480, 1599, 1801, 1970].map(|index| samples[index].left);
        assert_eq!(actual, expected, "sensitivity {sensitivity:#04x}");
    }
}

#[test]
fn adpcm_registers_do_not_restart_the_ssg_envelope() {
    let run = |address| {
        let mut opna = chip(1);
        for (register, value) in [(7, 0x3f), (8, 0x10), (11, 100), (13, 0)] {
            write(&mut opna, Bank::Main, register, value);
        }
        opna.advance_ticks(20_000).unwrap();
        write(&mut opna, Bank::Extended, address, 0);
        render(&mut opna, 20_000)
    };
    assert!(run(0x0b)[0].left > 0);
    assert_eq!(run(0x0d), run(0x0b));
}

#[test]
fn discarding_hours_of_ssg_at_once_matches_shorter_advances() {
    // The tone, noise and envelope pass 2^32 steps, the most 32 bits hold.
    const CHUNK: u64 = 1_000_000_007;
    // Both parities of the half periods that a repeating envelope skips.
    for (shape, chunks) in (0..16).flat_map(|shape| [(shape, 79), (shape, 80)]) {
        let make = || {
            let mut opna = chip(1);
            for (register, value) in [
                (0, 3),
                (2, 7),
                (6, 1),
                (7, 0x1c),
                (8, 15),
                (9, 15),
                (10, 0x10),
                (11, 1),
                (13, shape),
            ] {
                write(&mut opna, Bank::Main, register, value);
            }
            opna
        };
        let mut whole = make();
        whole.advance_ticks(CHUNK * chunks).unwrap();
        let mut split = make();
        for _ in 0..chunks {
            split.advance_ticks(CHUNK).unwrap();
        }
        assert!(
            render(&mut whole, 40_000) == render(&mut split, 40_000),
            "shape {shape:x}, {chunks} chunks"
        );
    }
}

#[test]
fn leaving_csm_within_a_pulse_releases_before_the_next_key() {
    // X88000M's PCM: the release turns the inverted SSG-type envelope over, so
    // the key that follows starts its attack from the quiet end.
    let mut opna = chip(1);
    for slot in 0..4 {
        for (register, value) in [
            (0x32, 1),
            (0x42, 0),
            (0x52, 20),
            (0x62, 0),
            (0x72, 0),
            (0x82, 15),
            (0x92, 0x0c),
        ] {
            write(&mut opna, Bank::Main, register + slot * 4, value);
        }
    }
    for (register, value) in [
        (0xa6, 0x32),
        (0xa2, 0),
        (0xb2, 7),
        (0xb6, 0xc0),
        (0x24, 0xfd),
        (0x25, 2),
        (0x27, 0x81),
    ] {
        write(&mut opna, Bank::Main, register, value);
    }
    // The pulse starts at 720 and would last 72 cycles.
    let mut samples = render(&mut opna, 730);
    write(&mut opna, Bank::Main, 0x27, 0);
    write(&mut opna, Bank::Main, 0x28, 0xf2);
    samples.extend(render(&mut opna, 3_000));
    let heard: Vec<_> = samples.iter().map(|s| s.left).collect();
    assert_eq!(heard[7..11], [0, 231, 700, 0]);
    assert!(heard[10..].iter().all(|&left| left == 0));
}

#[test]
fn skipping_envelope_cycles_keeps_the_direction_of_a_triangle() {
    // Pieces of 100 cycles are too short to skip a cycle of the envelope.
    for (shape, pieces) in (8..16).flat_map(|shape| (1..40).map(move |pieces| (shape, pieces))) {
        let make = || {
            let mut opna = chip(1);
            for (register, value) in [(7, 0x3f), (8, 0x10), (11, 1), (13, shape)] {
                write(&mut opna, Bank::Main, register, value);
            }
            opna
        };
        let mut whole = make();
        whole.advance_ticks(100 * pieces).unwrap();
        let mut split = make();
        for _ in 0..pieces {
            split.advance_ticks(100).unwrap();
        }
        assert!(
            render(&mut whole, 2_000) == render(&mut split, 2_000),
            "shape {shape:x}, {pieces} pieces"
        );
    }
}
